use super::*;

#[test]
fn unit_five_information_acquisition_preserves_each_questions_scoring() -> Result<()> {
    let server = Server::start()?;
    let job = server.import("Unit5 Play by the rules信息获取专项.docx")?;
    let review = job.manuscript.review.context("缺少录入预览")?;
    assert_eq!(review.kind, ReviewKind::Paper);
    let [suite] = review.groups.as_slice() else {
        bail!("文稿应产生一个录入单元");
    };
    let [information] = suite.groups.as_slice() else {
        bail!("文稿应只包含信息获取");
    };
    assert_eq!(information.title, "信息获取");
    let [choice, response] = information.groups.as_slice() else {
        bail!("信息获取应包含听选信息和回答问题");
    };
    assert_eq!((&*choice.title, choice.entries.len()), ("听选信息", 6));
    assert_eq!((&*response.title, response.entries.len()), ("回答问题", 4));
    let expected = [
        ("behind*yellow line", Some("ticket office||stairs")),
        ("let*get off*first", Some("tickets||number")),
        ("green light*cars", Some("broken||road*closed")),
        (
            "look*both ways",
            Some("phone*away||phones*away||next*green light"),
        ),
        ("hurt", Some("waste*time||cost*money")),
        (
            "report*messages||reporting*messages",
            Some("teacher||parents"),
        ),
        ("library", None),
        ("quiet", None),
        ("one hour||an hour", None),
        ("book", None),
    ];
    for (index, (entry, (keyword, wrong_answer))) in choice
        .entries
        .iter()
        .chain(&response.entries)
        .zip(expected)
        .enumerate()
    {
        assert_eq!(entry.number, Some(index as u16 + 1));
        assert_eq!(entry.score, Some(1.5));
        assert_eq!(
            entry
                .scoring
                .keyword
                .as_ref()
                .map(|field| field.text.as_str()),
            Some(keyword),
            "第 {} 题关键词",
            index + 1
        );
        assert_eq!(
            entry
                .scoring
                .wrong_answer
                .as_ref()
                .map(|field| field.text.as_str()),
            wrong_answer,
            "第 {} 题错误回答",
            index + 1
        );
        assert!(
            !entry.answers.is_empty(),
            "第 {} 题需保留参考答案",
            index + 1
        );
    }
    let audio = job.manuscript.segments;
    assert_eq!(audio.iter().filter(|segment| segment.included).count(), 14);
    assert!(audio.iter().all(|segment| {
        !["参考答案", "关键词", "错误回答"]
            .iter()
            .any(|label| segment.text.contains(label))
    }));
    Ok(())
}
