use super::*;

#[test]
#[ignore = "requires an installed Chromium browser"]
fn recording_card_keeps_long_answer_lists_and_scoring_in_the_same_question() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut browser = Browser::open_headless(directory.path(), "about:blank")?;
    let mut page = browser.page();
    page.eval(
        r#"document.body.innerHTML = `<main>
            <div class="qBox">第7题(录音题)</div>
            <section id="first"><span>小题 7(录音题)</span>
                <div class="editor-content" contenteditable="true"></div>
                <button onclick="addAnswer(this)">添加答案</button>
                <input placeholder="请输入关键词"><input placeholder="请输入错误回答">
                <div class="weightInputContent"><input value="0.8"></div>
            </section>
            <section id="second"><span>第 8 题（录音题）</span>
                <div class="editor-content" contenteditable="true"></div>
                <button>添加答案</button><input placeholder="请输入关键词" value="unchanged">
            </section></main>`;
        window.addAnswer = button => {
            const n = button.parentElement.querySelectorAll('.answer-row').length + 1;
            button.insertAdjacentHTML('beforebegin', '<div class="answer-row"><span>答案' + n + '</span><input></div>');
        };"#,
    )?;
    let first = card_expression("录音题", 0);
    let by_number = card_number_expression("录音题", 7);
    let answers = (1..=36).map(|n| format!("Answer {n}")).collect::<Vec<_>>();
    fill_answer_rows(&mut page, &first, &answers)?;
    let fields = test_scoring(
        "about seventy billion||around seventy billion",
        Some("a*b||c"),
    );
    scoring::fill(&mut page, &first, &fields)?;
    scoring::fill_keyword_weight(&mut page, &first, 0.7)?;
    scoring::verify(&mut page, &by_number, &fields)?;
    assert_eq!(page.eval(&format!("({by_number}).id"))?, "first");
    assert_eq!(
        page.eval("document.querySelector('#second input').value")?,
        "unchanged"
    );
    page.eval("document.querySelector('#first button').remove()")?;
    assert_eq!(
        page.eval(&format!("({first}) === null && ({by_number}) === null"))?,
        true
    );
    browser.close()
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn option_count_changes_only_delete_the_matching_option_row() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut browser = Browser::open_headless(directory.path(), "about:blank")?;
    let mut page = browser.page();
    page.eval(
        r#"document.body.innerHTML = `<div id="card">
          <div class="rich-text-editor"><div contenteditable="true" class="editor-content" data-placeholder="请输入听力原文">原文</div></div>
          <div id="options"></div>
          <button onclick="addOption()">添加选项</button>
          <button id="unrelated" onclick="this.remove()">删除</button>
        </div>`;
        window.addOption = () => document.querySelector('#options').insertAdjacentHTML('beforeend',
          '<div class="option-row"><div class="rich-text-editor"><div class="editor-content" contenteditable="true" data-placeholder="请输入选项"></div></div><button onclick="this.parentElement.remove()">删除</button></div>');
        addOption(); addOption(); addOption();"#,
    )?;
    let card = "document.querySelector('#card')";
    ensure_option_editors(&mut page, card, 2)?;
    assert_eq!(
        page.eval("document.querySelectorAll('.option-row').length")?,
        2
    );
    assert_eq!(page.eval("!!document.querySelector('#unrelated')")?, true);
    ensure_option_editors(&mut page, card, 4)?;
    assert_eq!(
        page.eval("document.querySelectorAll('.option-row').length")?,
        4
    );
    page.eval(
        "document.querySelectorAll('.option-row button').forEach(button => button.remove())",
    )?;
    assert!(ensure_option_editors(&mut page, card, 3).is_err());
    assert_eq!(page.eval("!!document.querySelector('#unrelated')")?, true);
    assert_eq!(
        page.eval("document.querySelectorAll('.option-row').length")?,
        4
    );
    browser.close()?;
    Ok(())
}

#[test]
#[ignore = "requires an installed Chromium browser"]
fn saved_picture_exposes_its_upload_without_clicking_the_file_picker() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut browser = Browser::open_headless(directory.path(), "about:blank")?;
    let mut page = browser.page();
    page.eval(
        r#"document.body.innerHTML = `<div id="card">
          <div class="examAudioContent"><span>原文音频</span><input id="audio" type="file"></div>
          <div class="contentImgBorder"><img id="picture" src="data:image/png;base64,iVBORw0KGgo=" style="width:40px;height:40px"></div>
        </div>`;
        document.querySelector('#picture').addEventListener('mouseenter', () => {
          if (document.querySelector('#image-input')) return;
          document.querySelector('.contentImgBorder').insertAdjacentHTML('beforeend',
            '<div><button onclick="window.pickerClicked=true">重新上传</button><input id="image-input" type="file" onchange="window.imageSelected=this.files[0].name"></div>');
        });"#,
    )?;
    let input = figure_file_input(&mut page, "document.querySelector('#card')")?;
    assert_eq!(page.eval(&format!("({input}).id"))?, "image-input");
    assert_ne!(page.eval("window.pickerClicked === true")?, true);
    let picture = directory.path().join("figure.png");
    fs::write(&picture, b"fixture")?;
    page.set_files_expression(&input, &[picture])?;
    assert_eq!(page.eval("window.imageSelected")?, "figure.png");
    assert_eq!(
        page.eval("document.querySelector('#audio').files.length")?,
        0
    );
    browser.close()?;
    Ok(())
}
