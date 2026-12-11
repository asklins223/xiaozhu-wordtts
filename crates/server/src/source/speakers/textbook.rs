use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use wordtts_protocol::{
    Language, Manuscript, ReviewGroup, ReviewKind, Segment, VoiceRole, speaker_key,
};

struct Dialogue {
    digest: &'static str,
    roles: &'static [(&'static str, VoiceRole)],
    label_correction: Option<(&'static str, &'static str)>,
}

const TENG_FEI: &[(&str, VoiceRole)] = &[("teng fei", VoiceRole::Male)];

// The digest covers every speaker label and turn in order. A title, a name, or a
// single familiar line is insufficient to use casting from a reference dialogue.
const DIALOGUES: &[Dialogue] = &[
    // PEP Grade 7, Starter Unit 1. Section A cast: https://zy.21cnjy.com/21145305
    Dialogue {
        digest: "419204d55ffa17d788537bcc3596dd1cdcd3e712f46599c035596571399d9b6c",
        roles: &[("fu xing", VoiceRole::Female)],
        label_correction: None,
    },
    // Section B 1b. The local companion retelling names Teng Fei and Yaming and uses "he".
    Dialogue {
        digest: "4bc3567af71d32202809416350270e056235af7a741f3a2527a8c0b47f61b1ec",
        roles: TENG_FEI,
        label_correction: None,
    },
    Dialogue {
        digest: "09c4fd8abbcb8818150c1a719fec98d8a7bb2dad1e6f4fc46f349d4296b5f03e",
        roles: TENG_FEI,
        label_correction: Some(("xiao ming", "Teng Fei")),
    },
    Dialogue {
        digest: "63e9432f58cd3caeb7d45b6bb8e31d717b872a266c147c0c580a41d3a8acd12b",
        roles: &[("yaming", VoiceRole::Male)],
        label_correction: None,
    },
    // PEP Grade 7, Unit 6 Section A. The teaching guide refers to Han Lin with
    // "his" in 1c and Lu Jiaqi with "she" in 2b: https://zy.21cnjy.com/21196751
    Dialogue {
        digest: "e81ef8cb028ada0b68c940eafe56ad44bf42f3a4a068659943373ea65ac881eb",
        roles: &[("han lin", VoiceRole::Male)],
        label_correction: None,
    },
    Dialogue {
        digest: "2ff1d206767f10bfd1214cf422ea277a83cb84ca72ff0a4fb28a3d071cb62504",
        roles: &[("lu jiaqi", VoiceRole::Female)],
        label_correction: None,
    },
    // PEP Grade 9, Unit 1 Section A 3c. The publisher's audio has a female
    // Reporter voice: https://www.pep.com.cn/yyszptzy/9s05Unit1SectionA3c.mp3
    Dialogue {
        digest: "f55c86bc538cd89f27794e207d87398b25cc0e10dd8fbb1738544a0727bffd39",
        roles: &[("reporter", VoiceRole::Female)],
        label_correction: None,
    },
    // PEP Grade 9, Unit 2 Section A 3b. The publisher's audio uses a female voice
    // for Chen Jie and a male voice for Yaming: https://www.pep.com.cn/yyszptzy/9s05Unit2SectionA3b.mp3
    Dialogue {
        digest: "7779409324f85bfdca90585a636bbc627e0c035123fc7c7730cefc9be63e7034",
        roles: &[("chen jie", VoiceRole::Female), ("yaming", VoiceRole::Male)],
        label_correction: None,
    },
];

pub(in crate::source) fn correct_speakers(manuscript: &mut Manuscript) {
    let corrections = matching_dialogues(manuscript)
        .into_iter()
        .filter_map(|(id, dialogue)| Some((id, dialogue.label_correction?)))
        .collect::<BTreeMap<_, _>>();
    if corrections.is_empty() {
        return;
    }
    for segment in &mut manuscript.segments {
        if let Some(&(original, corrected)) = corrections.get(&segment.id) {
            for speaker in segment
                .script
                .iter_mut()
                .filter_map(|line| line.speaker.as_mut())
            {
                if speaker_key(speaker) == original {
                    *speaker = corrected.into();
                }
            }
        }
    }
    if let Some(review) = &mut manuscript.review {
        correct_material_roles(&mut review.groups, &corrections);
    }
}

fn correct_material_roles(groups: &mut [ReviewGroup], corrections: &BTreeMap<u32, (&str, &str)>) {
    for group in groups {
        for material in group
            .entries
            .iter_mut()
            .flat_map(|entry| &mut entry.materials)
        {
            if let Some(&(original, corrected)) = corrections.get(&material.segment_id)
                && let Some(role) = &mut material.role
                && speaker_key(role) == original
            {
                *role = corrected.into();
            }
        }
        correct_material_roles(&mut group.groups, corrections);
    }
}

pub(crate) fn voice_roles(manuscript: &Manuscript) -> BTreeMap<String, VoiceRole> {
    let dialogues = matching_dialogues(manuscript);
    if dialogues.is_empty() {
        return BTreeMap::new();
    }
    let mut hints = BTreeMap::new();
    for segment in &manuscript.segments {
        for speaker in segment.utterances().filter_map(|line| line.speaker) {
            let key = speaker_key(speaker);
            let hint = dialogues.get(&segment.id).and_then(|dialogue| {
                dialogue
                    .roles
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, role)| *role)
            });
            // A same-name speaker in an unmatched passage is not identified by this reference.
            hints
                .entry(key)
                .and_modify(|previous| {
                    if *previous != hint {
                        *previous = None;
                    }
                })
                .or_insert(hint);
        }
    }
    hints
        .into_iter()
        .filter_map(|(name, hint)| Some((name, hint?)))
        .collect()
}

fn matching_dialogues(manuscript: &Manuscript) -> BTreeMap<u32, &'static Dialogue> {
    let mut result = BTreeMap::new();
    if let Some(review) = &manuscript.review
        && review.kind == ReviewKind::Textbook
    {
        let segments = manuscript
            .segments
            .iter()
            .map(|segment| (segment.id, segment))
            .collect();
        match_groups(&review.groups, &segments, &mut result);
    }
    result
}

fn match_groups(
    groups: &[ReviewGroup],
    segments: &BTreeMap<u32, &Segment>,
    matches: &mut BTreeMap<u32, &'static Dialogue>,
) {
    for group in groups {
        let ids = group
            .entries
            .iter()
            .flat_map(|entry| &entry.materials)
            .map(|material| material.segment_id)
            .collect::<BTreeSet<_>>();
        if let Some(digest) = digest(&ids, segments)
            && let Some(dialogue) = DIALOGUES.iter().find(|dialogue| dialogue.digest == digest)
        {
            matches.extend(ids.into_iter().map(|id| (id, dialogue)));
        }
        match_groups(&group.groups, segments, matches);
    }
}

fn digest(ids: &BTreeSet<u32>, segments: &BTreeMap<u32, &Segment>) -> Option<String> {
    let mut digest = Sha256::new();
    let mut previous = None;
    for id in ids {
        for line in segments.get(id)?.utterances() {
            if line.slot.language() != Language::English {
                return None;
            }
            let speaker = speaker_key(line.speaker?);
            if speaker.is_empty() {
                return None;
            }
            if previous.as_ref() == Some(&speaker) {
                // Word paragraph breaks do not split a turn when the same speaker continues.
                digest.update(b" ");
            } else {
                if previous.is_some() {
                    digest.update(b"\n");
                }
                digest.update(speaker.as_bytes());
                digest.update(b"\t");
                previous = Some(speaker);
            }
            let text = speaker_key(&line.text.replace(['‘', '’'], "'").replace(['“', '”'], "\""));
            digest.update(text.as_bytes());
        }
    }
    previous?;
    digest.update(b"\n");
    Some(
        digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}
