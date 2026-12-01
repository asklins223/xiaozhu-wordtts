//! 多人配音作品批次：一道题一个单元，只在字数和条目上限处拆分。

use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use wordtts_protocol::VoiceParams;

pub(crate) const MAX_TEXT_CHARS: usize = 9000;
pub(crate) const MAX_ITEMS_PER_WORK: usize = 120;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Row {
    pub text: String,
    /// 说话角色或槽位标签（用于交付时的音色归属说明）。
    pub label: String,
    pub voice_id: String,
    pub voice_name: String,
    pub params: VoiceParams,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Item {
    pub segment_id: u32,
    pub rows: Vec<Row>,
    pub char_count: usize,
}

impl Item {
    pub fn new(segment_id: u32, rows: Vec<Row>) -> Result<Self> {
        ensure!(!rows.is_empty(), "段落 {segment_id} 没有可朗读内容");
        let char_count = rows
            .iter()
            .map(|row| row.text.chars().count())
            .sum::<usize>();
        ensure!(char_count > 0, "段落 {segment_id} 文本为空");
        ensure!(
            char_count <= MAX_TEXT_CHARS,
            "段落 {segment_id} 超过讯飞多人配音安全上限 {MAX_TEXT_CHARS} 字，不能从段落内部拆分"
        );
        Ok(Self {
            segment_id,
            rows,
            char_count,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Work {
    pub id: String,
    pub name: String,
    pub items: Vec<Item>,
    pub char_count: usize,
}

impl Work {
    #[cfg(test)]
    pub fn item_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.items.iter().map(|item| item.segment_id)
    }
}

pub(crate) fn plan(items: Vec<Item>) -> Result<Vec<Work>> {
    ensure!(!items.is_empty(), "没有需要生成的段落");
    let mut seen = std::collections::BTreeSet::new();
    for item in &items {
        ensure!(
            seen.insert(item.segment_id),
            "批次中存在重复段落 {}",
            item.segment_id
        );
    }
    let mut works = Vec::new();
    let mut current = Vec::new();
    let mut current_chars = 0;
    for item in items {
        if !current.is_empty()
            && (current_chars + item.char_count > MAX_TEXT_CHARS
                || current.len() >= MAX_ITEMS_PER_WORK)
        {
            works.push(build_work(std::mem::take(&mut current), current_chars)?);
            current_chars = 0;
        }
        current_chars += item.char_count;
        current.push(item);
    }
    if !current.is_empty() {
        works.push(build_work(current, current_chars)?);
    }
    Ok(works)
}

fn build_work(items: Vec<Item>, char_count: usize) -> Result<Work> {
    let joined = items
        .iter()
        .map(|item| item.segment_id.to_string())
        .collect::<Vec<_>>()
        .join("|");
    let digest = Sha256::digest(joined.as_bytes());
    let short = digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let id = format!("composite:{short}");
    ensure!(id.len() <= 64, "批次 ID 过长");
    let name_digest = Sha256::digest(id.as_bytes());
    let name = format!(
        "wordtts_{}",
        name_digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    ensure!(name.chars().count() <= 25, "作品名称过长");
    Ok(Work {
        id,
        name,
        items,
        char_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(text: &str) -> Row {
        Row {
            text: text.into(),
            label: "默认女声".into(),
            voice_id: "xunfei:common:10000023".into(),
            voice_name: "晓燕".into(),
            params: VoiceParams::default(),
        }
    }

    fn item(id: u32, text: &str) -> Item {
        Item::new(id, vec![row(text)]).unwrap()
    }

    #[test]
    fn keeps_one_work_for_a_normal_document() {
        let works = plan(vec![item(1, "Hello"), item(2, "World")]).unwrap();
        assert_eq!(works.len(), 1);
        assert_eq!(works[0].item_ids().collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(works[0].char_count, 10);
        assert!(works[0].id.starts_with("composite:"));
        assert!(works[0].name.starts_with("wordtts_"));
    }

    #[test]
    fn splits_only_at_item_boundaries_when_the_text_limit_is_hit() {
        let item_chars = 4000;
        let works = plan(vec![
            item(1, &"a".repeat(item_chars)),
            item(2, &"b".repeat(item_chars)),
            item(3, &"c".repeat(item_chars)),
        ])
        .unwrap();
        assert_eq!(works.len(), 2);
        assert_eq!(works[0].item_ids().collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(works[1].item_ids().collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn splits_at_the_item_count_limit() {
        let items = (0..MAX_ITEMS_PER_WORK as u32 + 1)
            .map(|index| item(index, "Hello"))
            .collect::<Vec<_>>();
        let works = plan(items).unwrap();
        assert_eq!(works.len(), 2);
        assert_eq!(works[0].items.len(), MAX_ITEMS_PER_WORK);
        assert_eq!(works[1].items.len(), 1);
    }

    #[test]
    fn rejects_an_oversized_single_item() {
        let error = Item::new(1, vec![row(&"a".repeat(MAX_TEXT_CHARS + 1))]).unwrap_err();
        assert!(error.to_string().contains("安全上限"));
    }

    #[test]
    fn plan_is_stable_across_runs() {
        let items = || vec![item(1, "one"), item(2, "two"), item(3, "three")];
        let left = plan(items()).unwrap();
        let right = plan(items()).unwrap();
        assert_eq!(left.len(), right.len());
        assert_eq!(left[0].id, right[0].id);
        assert_eq!(left[0].name, right[0].name);
    }

    #[test]
    fn rejects_duplicate_segment_ids() {
        let error = plan(vec![item(1, "a"), item(1, "b")]).unwrap_err();
        assert!(error.to_string().contains("重复"));
    }

    #[test]
    fn rejects_empty_plans() {
        assert!(plan(Vec::new()).is_err());
    }

    #[test]
    fn multi_role_item_keeps_rows_in_order() {
        let made = Item::new(
            7,
            vec![row("（W）Hi."), row("M: Hello."), row("Reporter: Bye.")],
        )
        .unwrap();
        assert_eq!(made.rows.len(), 3);
        assert_eq!(made.char_count, 29);
    }

    #[test]
    fn counts_cjk_text_by_characters_not_bytes() {
        let made = Item::new(9, vec![row("你好世界")]).unwrap();
        assert_eq!(made.char_count, 4);
    }
}
