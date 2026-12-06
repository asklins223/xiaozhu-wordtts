use anyhow::{Context, Result, ensure};
use wordtts_protocol::{TextbookForm, speaker_key};

use super::{PARAGRAPHS, Paragraph, TextbookItem, card_editors, paragraph_title, sentence_cards};
use crate::browser::Page;
use crate::system_input::readback::TextbookDraftContent;

pub(super) fn verify_existing(
    page: &mut Page<'_>,
    form: TextbookForm,
    paragraphs: &[Paragraph],
    content: TextbookDraftContent,
) -> Result<()> {
    let paragraph_count = count(page, PARAGRAPHS)?;
    let allow_empty = content == TextbookDraftContent::Empty;
    if form == TextbookForm::Paragraph {
        ensure!(
            paragraph_count <= paragraphs.len() && (allow_empty || paragraph_count > 0),
            "原课文的段落结构与任务不一致"
        );
        for (index, paragraph) in paragraphs.iter().take(paragraph_count).enumerate() {
            let scope = format!("({PARAGRAPHS})[{index}]");
            if !paragraph.title.is_empty()
                || page
                    .eval(&format!("!!({})", paragraph_title(&scope)))?
                    .as_bool()
                    == Some(true)
            {
                field_is_missing(page, &paragraph_title(&scope), "value", &paragraph.title)
                    .with_context(|| format!("原课文第 {} 段标题不同", index + 1))?;
            }
            verify_sentences(
                page,
                &scope,
                paragraph.items.iter().collect::<Vec<_>>().as_slice(),
                allow_empty,
            )
            .with_context(|| format!("原课文第 {} 段需要核对", index + 1))?;
        }
    } else {
        ensure!(paragraph_count == 0, "原课文的录入形式与任务不一致");
        let items: Vec<_> = paragraphs
            .iter()
            .flat_map(|paragraph| &paragraph.items)
            .collect();
        verify_sentences(page, "document", &items, allow_empty)?;
    }
    Ok(())
}

fn verify_sentences(
    page: &mut Page<'_>,
    scope: &str,
    items: &[&TextbookItem],
    allow_empty: bool,
) -> Result<()> {
    let cards = sentence_cards(scope);
    let existing = count(page, &cards)?;
    ensure!(
        existing <= items.len() && (allow_empty || existing > 0),
        "原课文句子数量与任务不一致"
    );
    for (index, item) in items.iter().take(existing).enumerate() {
        verify_card(page, &format!("({cards})[{index}]"), item)
            .with_context(|| format!("原课文第 {} 条需要核对", index + 1))?;
    }
    Ok(())
}

fn count(page: &mut Page<'_>, collection: &str) -> Result<usize> {
    page.eval(&format!("({collection}).length"))?
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())
        .context("无法读取原课文结构")
}

pub(super) fn verify_card(page: &mut Page<'_>, card: &str, item: &TextbookItem) -> Result<()> {
    let [original, translation] = card_editors(card);
    field_is_missing(page, &original, "innerText", &item.text).context("核对原文")?;
    field_is_missing(page, &translation, "innerText", &item.translation).context("核对译文")?;
    let roles = page.eval(&format!(
        "Array.from(({card})?.querySelectorAll('.characterItem') || []).map(el => [el.textContent.trim(),el.classList.contains('characterSelected')])"
    ))?;
    let roles: Vec<(String, bool)> = serde_json::from_value(roles)?;
    let expected = item.role.as_deref().map(speaker_key);
    let found = roles
        .iter()
        .any(|(label, _)| Some(speaker_key(label)) == expected);
    ensure!(found || expected.is_none(), "原课文缺少任务配置的角色");
    ensure!(
        roles
            .iter()
            .filter(|(_, selected)| *selected)
            .all(|(label, _)| Some(speaker_key(label)) == expected),
        "原课文的角色已填写且与任务不一致"
    );
    empty_audio_input(page, card)?;
    Ok(())
}

pub(super) fn field_is_missing(
    page: &mut Page<'_>,
    field: &str,
    property: &str,
    expected: &str,
) -> Result<bool> {
    let value = page.eval(&format!("({field})?.{property} ?? null"))?;
    let actual = value.as_str().context("没有找到可核对的原课文字段")?;
    let matches = actual.split_whitespace().eq(expected.split_whitespace());
    ensure!(
        matches || actual.trim().is_empty(),
        "该字段已有内容且与任务不一致，已保留平台内容"
    );
    Ok(!matches)
}

pub(super) fn empty_audio_input(page: &mut Page<'_>, card: &str) -> Result<String> {
    let input = format!(
        r#"(() => {{
            const card = ({card});
            if (!card) return null;
            const hasAudio = Array.from(card.querySelectorAll('audio[src],audio source[src]')).some(el => el.getAttribute('src').trim());
            const hasName = Array.from(card.querySelectorAll('.showNameContent')).some(el => el.textContent.trim());
            const hasDelete = Array.from(card.querySelectorAll('.deleteBtn')).some(el => el.getClientRects().length && getComputedStyle(el).visibility !== 'hidden');
            if (hasAudio || hasName || hasDelete) return null;
            const files = Array.from(card.querySelectorAll('input[type="file"]'));
            return files.length === 1 && files[0].files?.length === 0 ? files[0] : null;
        }})()"#
    );
    ensure!(
        page.eval(&format!("!!({input})"))?.as_bool() == Some(true),
        "原课文已有音频或音频状态不明确，请核对后继续"
    );
    Ok(input)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::browser::Browser;
    use crate::system_input::textbook::{ContentWrite, fill_unit_content};

    #[test]
    #[ignore = "requires an installed Chromium browser"]
    fn external_textbook_fills_blanks_without_replacing_existing_fields() -> Result<()> {
        let root = tempfile::tempdir()?;
        let audio = root.path().join("fixture-sentence.mp3");
        fs::write(&audio, b"mp3")?;
        let path = root.path().join("existing.html");
        fs::write(
            &path,
            r#"<!doctype html><html><head><meta charset="utf-8"></head><body>
            <section class="expandContent" id="existing">
                <div class="editor-content" contenteditable="true" oninput="document.body.dataset.modified='yes'">Good morning.</div>
                <div class="editor-content" contenteditable="true"></div>
                <input type="file" onchange="this.parentElement.append(document.createTextNode(this.files[0].name))">
            </section>
            <section class="expandContent" id="other">
                <div class="editor-content" contenteditable="true">Conflicting text.</div>
                <div class="editor-content" contenteditable="true"></div>
                <input type="file" onchange="this.parentElement.append(document.createTextNode(this.files[0].name))">
            </section>
        </body></html>"#,
        )?;
        let paragraphs = [Paragraph {
            title: String::new(),
            items: [
                ("Good morning.", "早上好。"),
                ("See you later.", "回头见。"),
            ]
            .into_iter()
            .map(|(text, translation)| TextbookItem {
                text: text.into(),
                translation: translation.into(),
                audio: audio.clone(),
                role: None,
            })
            .collect(),
        }];
        let mut browser = Browser::open_headless(
            &root.path().join("browser"),
            &format!("file://{}", path.display()),
        )?;
        let mut page = browser.page();
        let run = |page: &mut Page<'_>| {
            fill_unit_content(
                page,
                TextbookForm::Synchronized,
                &paragraphs,
                ContentWrite::FillMissing(TextbookDraftContent::Present),
            )
        };
        assert!(run(&mut page).is_err());
        assert_eq!(
            page.eval("document.querySelector('#existing input').files.length")?
                .as_u64(),
            Some(0)
        );
        assert_eq!(
            page.eval(
                "document.querySelector('#existing .editor-content:nth-child(2)').innerText"
            )?
            .as_str(),
            Some("")
        );
        page.eval("document.querySelector('#other .editor-content').innerText = ''")?;
        page.eval("document.querySelector('#other').insertAdjacentHTML('beforeend', '<audio src=previous.mp3></audio>')")?;
        assert!(run(&mut page).is_err());
        assert_eq!(
            page.eval("document.querySelector('#existing input').files.length")?
                .as_u64(),
            Some(0)
        );
        page.eval("document.querySelector('#other audio').remove()")?;
        run(&mut page)?;
        assert_eq!(
            page.eval("document.body.dataset.modified || ''")?.as_str(),
            Some("")
        );
        assert_eq!(
            page.eval(
                "document.querySelector('#existing .editor-content:nth-child(2)').innerText"
            )?
            .as_str(),
            Some("早上好。")
        );
        assert_eq!(
            page.eval("document.querySelector('#other .editor-content').innerText")?
                .as_str(),
            Some("See you later.")
        );
        assert_eq!(
            page.eval("document.querySelector('#other input').files.length")?
                .as_u64(),
            Some(1)
        );
        page.eval("document.querySelectorAll('.expandContent').forEach(card => card.remove())")?;
        assert!(run(&mut page).is_err());
        verify_existing(
            &mut page,
            TextbookForm::Synchronized,
            &paragraphs,
            TextbookDraftContent::Empty,
        )?;
        browser.close()
    }
}
