use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use wordtts_protocol::{Manuscript, ReviewGroup, ReviewKind, ScriptLine, VoiceRole, speaker_key};

use super::language;

mod textbook;

pub(super) use textbook::correct_speakers as correct_textbook_speakers;
pub(crate) use textbook::voice_roles as textbook_voice_roles;

static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[（(]\s*([WwMmＷｗＭｍ])\s*[）)]\s*[:：]?|([WwMmＷｗＭｍ])\s*[:：])\s*(.*)$")
        .unwrap()
});
static NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Z\p{Han}][A-Za-z\p{Han} .'’\-]{0,28})\s*[:：]\s*(.+)$").unwrap()
});

pub fn populate(manuscript: &mut Manuscript) {
    if let Some(review) = manuscript
        .review
        .as_mut()
        .filter(|review| review.kind == ReviewKind::Textbook)
    {
        let source_text = manuscript
            .segments
            .iter()
            .map(|segment| (segment.id, segment.text.as_str()))
            .collect();
        restore_textbook_roles(&mut review.groups, &source_text);
    }
    let mut declared = HashMap::new();
    if let Some(review) = &manuscript.review {
        collect_names(&review.groups, &mut declared);
    }
    for segment in &mut manuscript.segments {
        if segment.script.is_empty() {
            segment.script = script(&segment.text, declared.get(&segment.id).copied());
        }
    }
}

fn restore_textbook_roles(groups: &mut [ReviewGroup], source_text: &HashMap<u32, &str>) {
    for group in groups {
        if group.title == "段落跟读" {
            let roles: Vec<_> = group
                .entries
                .iter()
                .map(|entry| {
                    entry.materials.first().and_then(|material| {
                        let text = source_text.get(&material.segment_id)?;
                        named(text.lines().next()?).map(|(name, _)| name)
                    })
                })
                .collect();
            let distinct = roles
                .iter()
                .flatten()
                .map(|name| speaker_key(name))
                .collect::<HashSet<_>>();
            if distinct.len() >= 2 {
                for (entry, name) in group.entries.iter_mut().zip(roles) {
                    if let Some(name) = name {
                        for material in &mut entry.materials {
                            if material.role.is_none() {
                                material.role = Some(name.to_owned());
                            }
                        }
                    }
                }
            }
        }
        restore_textbook_roles(&mut group.groups, source_text);
    }
}

fn collect_names<'a>(groups: &'a [ReviewGroup], names: &mut HashMap<u32, &'a str>) {
    for group in groups {
        for entry in &group.entries {
            names.extend(entry.materials.iter().filter_map(|material| {
                material
                    .role
                    .as_deref()
                    .map(|role| (material.segment_id, role))
            }));
        }
        collect_names(&group.groups, names);
    }
}

fn script(text: &str, declared: Option<&str>) -> Vec<ScriptLine> {
    let allow_names = text
        .lines()
        .filter_map(named)
        .map(|(name, _)| speaker_key(name))
        .collect::<HashSet<_>>()
        .len()
        >= 2;
    let mut lines: Vec<ScriptLine> = Vec::new();
    let mut speaker = declared.filter(|name| gender(name).is_none());
    let mut role = declared.and_then(default_role);
    let mut marked = declared.is_some();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let spoken = if let Some(marker) = MARKER.captures(line) {
            marked = true;
            speaker = None;
            role = marker
                .get(1)
                .or_else(|| marker.get(2))
                .and_then(|value| gender(value.as_str()));
            marker.get(3).map_or("", |value| value.as_str()).trim()
        } else if let Some((name, spoken)) = named(line).filter(|(name, _)| {
            allow_names
                || declared.is_some_and(|declared| speaker_key(name) == speaker_key(declared))
        }) {
            marked = true;
            speaker = Some(name);
            role = default_role(name);
            spoken
        } else {
            line
        };
        if spoken.is_empty() {
            continue;
        }
        if let Some(last) = lines.last_mut()
            && last.speaker.as_deref() == speaker
            && last.role == role
        {
            last.text.push('\n');
            last.text.push_str(spoken);
        } else {
            lines.push(ScriptLine {
                role,
                speaker: speaker.map(str::to_owned),
                language: None,
                text: spoken.to_owned(),
            });
        }
    }
    if !marked {
        return Vec::new();
    }
    for line in &mut lines {
        line.language = Some(language(&line.text));
    }
    lines
}

fn named(line: &str) -> Option<(&str, &str)> {
    let captures = NAME.captures(line.trim())?;
    let name = captures.get(1)?.as_str().trim();
    let spoken = captures.get(2)?.as_str().trim();
    if gender(name).is_some()
        || name.split_whitespace().count() > 4
        || spoken.starts_with("//")
        || matches!(
            speaker_key(name).as_str(),
            "note"
                | "question"
                | "answer"
                | "answers"
                | "example"
                | "title"
                | "translation"
                | "提示"
                | "说明"
                | "翻译"
                | "中文"
                | "答案"
                | "录音原文"
        )
    {
        return None;
    }
    Some((name, spoken))
}

fn gender(marker: &str) -> Option<VoiceRole> {
    match marker {
        "W" | "w" | "Ｗ" | "ｗ" => Some(VoiceRole::Female),
        "M" | "m" | "Ｍ" | "ｍ" => Some(VoiceRole::Male),
        _ => None,
    }
}

fn default_role(name: &str) -> Option<VoiceRole> {
    if let Some(role) = gender(name) {
        return Some(role);
    }
    let first = name.split_whitespace().next()?.trim_end_matches('.');
    match first.to_ascii_lowercase().as_str() {
        "mr" | "sir" => Some(VoiceRole::Male),
        "ms" | "mrs" | "miss" => Some(VoiceRole::Female),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_document_speakers_and_does_not_read_markers() {
        let lines = script(
            "（Ｗ）Hello.\nM: Good morning.\nReporter: How are you?\nMr Yan: Fine.\nThank you.",
            None,
        );
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].role, Some(VoiceRole::Female));
        assert_eq!(lines[0].text, "Hello.");
        assert_eq!(lines[1].role, Some(VoiceRole::Male));
        assert_eq!(lines[2].speaker.as_deref(), Some("Reporter"));
        assert_eq!(lines[3].speaker.as_deref(), Some("Mr Yan"));
        assert_eq!(lines[3].role, Some(VoiceRole::Male));
        assert_eq!(lines[3].text, "Fine.\nThank you.");
        assert!(script("Note: A regular colon.\nExample: an ordinary label.", None).is_empty());
        assert_eq!(
            script("Good morning.", Some("Adam"))[0].speaker.as_deref(),
            Some("Adam")
        );
    }
}
