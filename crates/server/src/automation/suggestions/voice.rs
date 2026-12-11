use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use serde::Deserialize;
use wordtts_protocol::{
    GenerateRequest, Language, Manuscript, ReviewGroup, Segment, Voice, VoiceRole, VoiceSettings,
    VoiceSlot, speaker_key, xunfei_common_id,
};

use super::{Answer, Candidate, Catalog, Decider, Decision, Task};
use crate::error::ServiceError;

mod allocation;
mod evidence;

/// 公开的英语姓名统计，只用于仅凭姓名时的常见性别判断。
#[derive(Deserialize)]
struct NameModel {
    male: BTreeSet<String>,
    female: BTreeSet<String>,
}

static NAMES: LazyLock<NameModel> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/assets/english-name-gender-v1.json"
    )))
    .expect("内置的英语姓名性别数据无效")
});

const NAME_MODEL: &str = "english-name-gender-v1";
const TEXTBOOK_REFERENCE: &str = "pep-textbook-dialogues-v1";

fn name_gender(label: &str) -> Option<VoiceRole> {
    let name = label.split_whitespace().next()?.to_ascii_lowercase();
    if NAMES.male.contains(&name) {
        Some(VoiceRole::Male)
    } else if NAMES.female.contains(&name) {
        Some(VoiceRole::Female)
    } else {
        None
    }
}

struct Role<'a> {
    label: &'a str,
    slots: BTreeSet<VoiceSlot>,
    lines: Vec<String>,
    evidence: evidence::Evidence,
}

enum VoiceEvidence {
    Manuscript,
    TextbookReference,
    Name,
    Model(Option<u8>),
}

struct RoleOffer<'a> {
    key: &'a str,
    label: &'a str,
    compatible: Vec<&'a Voice>,
    evidence: VoiceEvidence,
}

impl Role<'_> {
    fn model_evidence(&self, paragraphs: &[&str]) -> String {
        let name = super::key(self.label);
        let mut lines = vec![format!("角色：{}", self.label)];
        if !self.lines.is_empty() {
            lines.push("台词：".into());
            lines.extend(self.lines.iter().cloned());
        }
        let notes = paragraphs
            .iter()
            .filter(|text| !name.is_empty() && super::key(text).contains(&name))
            .take(3);
        let mut has_notes = false;
        for note in notes {
            if !has_notes {
                lines.push("角色表：".into());
                has_notes = true;
            }
            lines.push(note.chars().take(240).collect());
        }
        lines.join("\n")
    }

    fn gender(
        &self,
        paragraphs: &[&str],
        textbook_role: Option<VoiceRole>,
        decider: Option<&dyn Decider>,
    ) -> (Option<VoiceRole>, VoiceEvidence) {
        match self.evidence.resolution() {
            evidence::Resolution::Known(gender) => {
                return (Some(gender), VoiceEvidence::Manuscript);
            }
            evidence::Resolution::Conflict => return (None, VoiceEvidence::Manuscript),
            evidence::Resolution::Unknown => {}
        }
        if evidence::collective(self.label) {
            return (None, VoiceEvidence::Manuscript);
        }
        if let Some(gender) = textbook_role {
            return (Some(gender), VoiceEvidence::TextbookReference);
        }
        if let Some(gender) = name_gender(self.label) {
            return (Some(gender), VoiceEvidence::Name);
        }
        let Some(decider) = decider else {
            return (None, VoiceEvidence::Manuscript);
        };
        match decider.choose(
            Task::Voice,
            &self.model_evidence(paragraphs),
            &["男声", "女声"],
        ) {
            Ok(Answer::Selected {
                index: 0,
                confidence,
            }) => (
                Some(VoiceRole::Male),
                VoiceEvidence::Model(Some(confidence)),
            ),
            Ok(Answer::Selected {
                index: 1,
                confidence,
            }) => (
                Some(VoiceRole::Female),
                VoiceEvidence::Model(Some(confidence)),
            ),
            Ok(_) => (None, VoiceEvidence::Model(None)),
            Err(error) => {
                eprintln!("本机判定模型未能推荐角色音色：{error}");
                (None, VoiceEvidence::Manuscript)
            }
        }
    }
}

#[derive(Default)]
struct VoiceGroup {
    roles: BTreeSet<String>,
    fixed_voices: BTreeSet<String>,
}

impl VoiceGroup {
    fn from_segments<'a>(
        segments: impl IntoIterator<Item = &'a Segment>,
        settings: &VoiceSettings,
        voices: &[Voice],
    ) -> Self {
        let mut group = Self::default();
        for utterance in segments.into_iter().flat_map(Segment::utterances) {
            if let Some(name) = utterance.speaker {
                group.roles.insert(speaker_key(name));
            } else if let Some(id) = resolved_voice(settings, voices, utterance.slot) {
                group.fixed_voices.insert(id.to_owned());
            }
        }
        group
    }

    fn occupied<'a>(
        &'a self,
        role: &'a str,
        assigned: &'a BTreeMap<String, String>,
    ) -> impl Iterator<Item = &'a str> {
        self.fixed_voices.iter().map(String::as_str).chain(
            self.roles
                .iter()
                .filter(move |other| other.as_str() != role)
                .filter_map(|other| assigned.get(other).map(String::as_str)),
        )
    }
}

fn occupied_voices<'a>(
    groups: &'a [VoiceGroup],
    role: &'a str,
    assigned: &'a BTreeMap<String, String>,
) -> BTreeSet<&'a str> {
    groups
        .iter()
        .filter(|group| group.roles.contains(role))
        .flat_map(|group| group.occupied(role, assigned))
        .collect()
}

fn resolved_voice<'a>(
    settings: &'a VoiceSettings,
    voices: &'a [Voice],
    slot: VoiceSlot,
) -> Option<&'a str> {
    let slot = settings.fallback_slot(slot);
    settings
        .voice(slot)
        .or_else(|| slot.default_voice(voices).map(|voice| voice.id.as_str()))
}

fn collect_groups(
    review: &[ReviewGroup],
    active: &BTreeMap<u32, &Segment>,
    settings: &VoiceSettings,
    voices: &[Voice],
    covered: &mut BTreeSet<u32>,
    groups: &mut Vec<VoiceGroup>,
) {
    for group in review {
        let ids = group
            .entries
            .iter()
            .flat_map(|entry| &entry.materials)
            .map(|material| material.segment_id)
            .collect::<BTreeSet<_>>();
        if !ids.is_empty() {
            groups.push(VoiceGroup::from_segments(
                ids.iter().filter_map(|id| active.get(id).copied()),
                settings,
                voices,
            ));
            covered.extend(ids);
        }
        collect_groups(&group.groups, active, settings, voices, covered, groups);
    }
}

pub(in crate::automation) fn english_xunfei(voice: &Voice) -> bool {
    xunfei_common_id(&voice.id).is_some()
        && voice.language == Language::English
        && voice
            .locale
            .split(['-', '_'])
            .next()
            .is_some_and(|locale| locale.eq_ignore_ascii_case("en"))
}

pub(in crate::automation) fn suggest(
    manuscript: &Manuscript,
    request: &mut GenerateRequest,
    voices: &[Voice],
    decider: Option<&dyn Decider>,
) -> Result<Vec<Decision>, ServiceError> {
    let active = manuscript
        .segments
        .iter()
        .zip(&request.segments)
        .filter(|(_, edit)| edit.included)
        .map(|(segment, _)| (segment.id, segment))
        .collect::<BTreeMap<_, _>>();
    let mut roles = BTreeMap::<String, Role<'_>>::new();
    for utterance in active.values().flat_map(|segment| segment.utterances()) {
        if let Some(label) = utterance.speaker {
            let role = roles.entry(speaker_key(label)).or_insert_with(|| Role {
                label,
                slots: BTreeSet::new(),
                lines: Vec::new(),
                evidence: evidence::Evidence::default(),
            });
            role.slots.insert(utterance.slot);
            let line = utterance.text.trim();
            if !line.is_empty()
                && role.lines.len() < 4
                && !role.lines.iter().any(|item| item == line)
            {
                role.lines.push(line.chars().take(160).collect());
            }
            let parsed = match utterance.slot {
                VoiceSlot::EnglishMale => Some(VoiceRole::Male),
                VoiceSlot::EnglishFemale => Some(VoiceRole::Female),
                _ => None,
            };
            for gender in parsed
                .into_iter()
                .chain(evidence::introduction(utterance.text))
            {
                role.evidence.record(gender);
            }
        }
    }
    if roles.is_empty() {
        return Ok(Vec::new());
    }

    let mut groups = Vec::new();
    let mut covered = BTreeSet::new();
    if let Some(review) = &manuscript.review {
        let speakers = manuscript
            .segments
            .iter()
            .flat_map(Segment::utterances)
            .filter_map(|utterance| utterance.speaker);
        for (key, declared) in evidence::cast(&review.paragraphs, speakers) {
            if let Some(role) = roles.get_mut(&key) {
                role.evidence.include(&declared);
            }
        }
        collect_groups(
            &review.groups,
            &active,
            &request.settings,
            voices,
            &mut covered,
            &mut groups,
        );
    }
    groups.extend(
        active
            .iter()
            .filter(|(id, _)| !covered.contains(id))
            .map(|(_, segment)| VoiceGroup::from_segments([*segment], &request.settings, voices)),
    );

    let paragraphs: Vec<&str> = manuscript
        .review
        .iter()
        .flat_map(|review| &review.paragraphs)
        .map(|paragraph| paragraph.text.as_str())
        .collect();
    let english_voices: Vec<_> = voices
        .iter()
        .filter(|voice| english_xunfei(voice))
        .collect();
    let textbook_roles = crate::source::speakers::textbook_voice_roles(manuscript);
    let mut allocation = allocation::Allocation::new(&groups);
    let mut reference_candidates = Vec::new();
    let mut offers = Vec::new();
    for (key, role) in &mut roles {
        if let Some(gender) = evidence::label(role.label) {
            role.evidence.record(gender);
        }
        let fixed = occupied_voices(&groups, key, &request.settings.role_voices);
        let manual = request.settings.role_voices.get(key);
        if manual.is_some_and(|id| !fixed.contains(id.as_str())) {
            continue;
        }
        let english = role
            .slots
            .iter()
            .all(|slot| slot.language() == Language::English);
        let available = english_voices
            .iter()
            .copied()
            .filter(|voice| english && !fixed.contains(voice.id.as_str()));
        let decider = decider.filter(|_| {
            available
                .clone()
                .any(|voice| allocation.available(key, &voice.id))
        });
        let (gender, evidence) =
            role.gender(&paragraphs, textbook_roles.get(key).copied(), decider);
        let compatible: Vec<_> = available
            .filter(|voice| gender.is_none_or(|gender| voice.gender == Some(gender)))
            .collect();
        if let Some(gender) = gender
            && manual.is_none()
        {
            let slot = VoiceSlot::for_text(Language::English, Some(gender));
            let default = resolved_voice(&request.settings, voices, slot);
            let mut candidates: Vec<_> = compatible.iter().map(|voice| voice.id.as_str()).collect();
            if let Some(index) = candidates.iter().position(|id| Some(*id) == default) {
                candidates[..=index].rotate_right(1);
            }
            if matches!(evidence, VoiceEvidence::TextbookReference) {
                reference_candidates.push((key, candidates));
            } else {
                allocation.add(key, candidates);
            }
        }
        offers.push(RoleOffer {
            key,
            label: role.label,
            compatible,
            evidence,
        });
    }

    // A reference can fill a missing voice without taking a preferred voice from an existing recommendation.
    for (role, candidates) in reference_candidates {
        allocation.add(role, candidates);
    }
    allocation.complete();
    let mut decisions = Vec::with_capacity(offers.len());
    for offer in offers {
        let key = offer.key;
        let selected = allocation.voice(key);
        let occupied = occupied_voices(&groups, key, &request.settings.role_voices);
        let candidates = offer
            .compatible
            .iter()
            .filter(|voice| !occupied.contains(voice.id.as_str()))
            .map(|voice| {
                Candidate::new(
                    &voice.id,
                    &voice.name,
                    if selected == Some(voice.id.as_str()) {
                        100
                    } else {
                        70
                    },
                )
            })
            .collect();
        let mut decision = Decision::rank(
            format!("role.{key}"),
            Catalog::Voice,
            candidates,
            offer.label,
        );
        match offer.evidence {
            VoiceEvidence::Model(confidence) => {
                decision.attribute_to_model(confidence.filter(|_| decision.applied));
            }
            VoiceEvidence::Name => decision.model = Some(NAME_MODEL.into()),
            VoiceEvidence::TextbookReference => {
                decision.model = Some(TEXTBOOK_REFERENCE.into());
                if !decision.applied {
                    decision.suggested = None;
                    decision.confidence = None;
                }
            }
            VoiceEvidence::Manuscript if !decision.applied => {
                decision.suggested = None;
                decision.confidence = None;
            }
            VoiceEvidence::Manuscript => {}
        }
        if let Some(id) = decision.accepted() {
            request
                .settings
                .role_voices
                .insert(key.to_owned(), id.to_owned());
        }
        decisions.push(decision);
    }
    Ok(decisions)
}

#[cfg(test)]
mod tests {
    use wordtts_protocol::{
        ManuscriptReview, ReviewEntry, ReviewKind, ReviewMaterial, ReviewParagraph, ScriptLine,
        SegmentEdit, SegmentKind, SourceFormat, XUNFEI_AMANDA, XUNFEI_GEORGE, XUNFEI_XIAOYAN,
    };

    use super::*;

    fn names() -> Names {
        Names
    }

    struct Names;

    impl Decider for Names {
        fn choose(
            &self,
            task: Task,
            evidence: &str,
            _options: &[&str],
        ) -> Result<Answer, ServiceError> {
            assert!(matches!(task, Task::Voice));
            let key = super::super::key(evidence);
            let answer = if ["alice", "betty", "emma"]
                .iter()
                .any(|name| key.contains(name))
            {
                Some(1)
            } else if key.contains("tom") {
                Some(0)
            } else {
                None
            };
            Ok(answer.map_or(Answer::Unsure, |index| Answer::Selected {
                index,
                confidence: 90,
            }))
        }
    }

    fn segment(id: u32, speaker: Option<&str>, role: Option<VoiceRole>) -> Segment {
        Segment {
            id,
            location: String::new(),
            text: "Sample".into(),
            language: Language::English,
            kind: SegmentKind::Text,
            included: true,
            filename_stem: None,
            voice_role: None,
            script: vec![ScriptLine {
                role,
                speaker: speaker.map(str::to_owned),
                language: None,
                text: "Sample".into(),
            }],
        }
    }

    fn group(title: &str, ids: &[u32]) -> ReviewGroup {
        ReviewGroup {
            entries: vec![ReviewEntry {
                materials: ids
                    .iter()
                    .map(|id| ReviewMaterial {
                        segment_id: *id,
                        source: None,
                        plays: None,
                        part: None,
                        sheet_column: None,
                        role: None,
                        question_prompt: false,
                    })
                    .collect(),
                ..Default::default()
            }],
            ..ReviewGroup::named(title, None)
        }
    }

    fn voice(id: &str, locale: &str, language: Language, gender: VoiceRole) -> Voice {
        Voice {
            id: id.into(),
            name: id.into(),
            locale: locale.into(),
            language,
            gender: Some(gender),
            avatar_url: None,
            sample_url: None,
            tags: Vec::new(),
        }
    }

    const FEMALE_ALT: &str = "xunfei:common:70001";
    const FEMALE_SECOND: &str = "xunfei:common:70002";

    fn fixture() -> (Manuscript, GenerateRequest, Vec<Voice>) {
        let segments = vec![
            segment(1, None, Some(VoiceRole::Female)),
            segment(2, Some("Alice"), None),
            segment(3, Some("Betty"), None),
            segment(4, Some("Tom"), None),
            segment(5, Some("Emma"), None),
        ];
        let request = GenerateRequest {
            expected_version: 1,
            settings: VoiceSettings {
                english_male: Some(XUNFEI_GEORGE.into()),
                english_female: Some(XUNFEI_AMANDA.into()),
                question_stem: Some(XUNFEI_XIAOYAN.into()),
                ..Default::default()
            },
            segments: segments
                .iter()
                .map(|segment| SegmentEdit {
                    id: segment.id,
                    included: true,
                })
                .collect(),
        };
        let manuscript = Manuscript {
            title: "Sample".into(),
            filename: "sample.docx".into(),
            format: SourceFormat::Docx,
            segments,
            review: Some(ManuscriptReview::new(
                ReviewKind::Paper,
                vec![
                    group("Dialogue A", &[1, 2, 3, 4]),
                    group("Dialogue B", &[1, 5]),
                ],
            )),
        };
        let voices = vec![
            voice(
                "edge:en-US:A",
                "en-US",
                Language::English,
                VoiceRole::Female,
            ),
            voice(
                "xunfei:common:70003",
                "mul",
                Language::English,
                VoiceRole::Female,
            ),
            voice(
                XUNFEI_XIAOYAN,
                "zh-CN",
                Language::Chinese,
                VoiceRole::Female,
            ),
            voice(XUNFEI_AMANDA, "en-US", Language::English, VoiceRole::Female),
            voice(FEMALE_ALT, "en-US", Language::English, VoiceRole::Female),
            voice(FEMALE_SECOND, "en-US", Language::English, VoiceRole::Female),
            voice(XUNFEI_GEORGE, "en-US", Language::English, VoiceRole::Male),
        ];
        (manuscript, request, voices)
    }

    #[test]
    fn uses_distinct_english_voices_in_each_group_and_keeps_fixed_slots() {
        let (manuscript, mut request, voices) = fixture();
        let decisions = suggest(&manuscript, &mut request, &voices, Some(&names())).unwrap();
        assert_eq!(decisions.len(), 4);
        assert!(decisions.iter().all(|decision| decision.applied));
        assert_eq!(request.settings.role_voices["alice"], FEMALE_ALT);
        assert_eq!(request.settings.role_voices["betty"], FEMALE_SECOND);
        assert_eq!(request.settings.role_voices["emma"], FEMALE_ALT);
        assert_eq!(request.settings.role_voices["tom"], XUNFEI_GEORGE);
        assert_eq!(
            request.settings.english_female.as_deref(),
            Some(XUNFEI_AMANDA)
        );
        assert_eq!(
            request.settings.english_male.as_deref(),
            Some(XUNFEI_GEORGE)
        );
        assert_eq!(
            request.settings.question_stem.as_deref(),
            Some(XUNFEI_XIAOYAN)
        );
    }

    #[test]
    fn reallocates_automatic_voices_in_overlapping_groups() {
        let (mut manuscript, mut request, mut voices) = fixture();
        manuscript.segments = vec![
            segment(1, None, None),
            segment(2, Some("Alice"), Some(VoiceRole::Female)),
            segment(3, Some("Betty"), Some(VoiceRole::Female)),
        ];
        manuscript.review.as_mut().unwrap().groups = vec![
            group("Alice and Betty", &[2, 3]),
            group("Betty and narrator", &[1, 3]),
        ];
        request.segments.truncate(3);
        request.settings.english = Some(FEMALE_ALT.into());
        voices.retain(|voice| matches!(voice.id.as_str(), XUNFEI_AMANDA | FEMALE_ALT));

        let mut manual = request.clone();
        manual
            .settings
            .role_voices
            .insert("alice".into(), XUNFEI_AMANDA.into());
        let decisions = suggest(&manuscript, &mut manual, &voices, None).unwrap();
        assert_eq!(manual.settings.role_voices["alice"], XUNFEI_AMANDA);
        assert!(!manual.settings.role_voices.contains_key("betty"));
        assert_eq!(manual.settings.english.as_deref(), Some(FEMALE_ALT));
        assert!(
            decisions
                .iter()
                .any(|decision| decision.field == "role.betty" && !decision.applied)
        );

        let decisions = suggest(&manuscript, &mut request, &voices, None).unwrap();
        assert_eq!(request.settings.english.as_deref(), Some(FEMALE_ALT));
        assert!(
            decisions.iter().all(|decision| decision.applied),
            "an available combination must use both voices"
        );
        assert_eq!(request.settings.role_voices["alice"], FEMALE_ALT);
        assert_eq!(request.settings.role_voices["betty"], XUNFEI_AMANDA);
    }

    #[test]
    fn uses_verified_textbook_dialogues_and_keeps_manual_choices() {
        let filename = "课文跟读-7上-Starter Unit 1 Hello.docx";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/documents")
            .join(filename);
        let mut manuscript = crate::source::parse(&path, filename.into(), SourceFormat::Docx)
            .unwrap()
            .manuscript;
        let (_, mut request, voices) = fixture();
        request.segments = manuscript
            .segments
            .iter()
            .map(|segment| SegmentEdit {
                id: segment.id,
                included: segment.included,
            })
            .collect();
        let utterances = || manuscript.segments.iter().flat_map(Segment::utterances);
        assert!(utterances().all(|line| line.speaker != Some("Xiao ming")));
        assert!(utterances().any(|line| {
            line.speaker == Some("Teng Fei") && line.text.contains("I'm Teng Fei.")
        }));

        let mut automatic = request.clone();
        let decisions = suggest(&manuscript, &mut automatic, &voices, None).unwrap();
        assert_eq!(automatic.settings.role_voices["emma"], XUNFEI_AMANDA);
        assert_eq!(automatic.settings.role_voices["fu xing"], FEMALE_ALT);
        assert_eq!(automatic.settings.role_voices["teng fei"], XUNFEI_GEORGE);
        assert_eq!(automatic.settings.role_voices["yaming"], XUNFEI_GEORGE);
        assert!(!automatic.settings.role_voices.contains_key("class"));
        assert!(decisions.iter().any(|decision| {
            decision.field == "role.fu xing"
                && decision.model.as_deref() == Some(TEXTBOOK_REFERENCE)
        }));

        let mut manual = request.clone();
        manual
            .settings
            .role_voices
            .insert("fu xing".into(), FEMALE_SECOND.into());
        suggest(&manuscript, &mut manual, &voices, None).unwrap();
        assert_eq!(manual.settings.role_voices["fu xing"], FEMALE_SECOND);
        assert_eq!(
            manual.settings.english_female,
            request.settings.english_female
        );

        let id = manuscript.segments.last().unwrap().id + 1;
        manuscript.segments.push(segment(id, Some("Fu Xing"), None));
        request.segments.push(SegmentEdit { id, included: true });
        suggest(&manuscript, &mut request, &voices, None).unwrap();
        assert!(!request.settings.role_voices.contains_key("fu xing"));
        assert_eq!(request.settings.role_voices["teng fei"], XUNFEI_GEORGE);
    }

    #[test]
    fn verifies_casting_across_line_breaks_in_the_same_turn() {
        for (filename, role) in [
            ("人教九上课文跟读U1.docx", "Reporter"),
            ("人教九上课文跟读U2.docx", "Chen Jie"),
        ] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../examples/documents")
                .join(filename);
            let mut manuscript = crate::source::parse(&path, filename.into(), SourceFormat::Docx)
                .unwrap()
                .manuscript;
            let role_key = speaker_key(role);
            let segment = manuscript
                .segments
                .iter_mut()
                .find(|segment| {
                    segment
                        .script
                        .first()
                        .and_then(|line| line.speaker.as_deref())
                        == Some(role)
                })
                .unwrap();
            let id = segment.id;
            let line = &mut segment.script[0];
            let (first, rest) = line.text.split_once(' ').unwrap();
            let mut continuation = line.clone();
            continuation.text = rest.into();
            line.text = first.into();
            segment.script.push(continuation);

            assert_eq!(
                crate::source::speakers::textbook_voice_roles(&manuscript)[&role_key],
                VoiceRole::Female
            );

            let segment = manuscript
                .segments
                .iter_mut()
                .find(|segment| segment.id == id)
                .unwrap();
            segment.script[1].text = "A different sentence.".into();
            assert!(
                !crate::source::speakers::textbook_voice_roles(&manuscript).contains_key(&role_key)
            );
        }
    }

    #[test]
    fn keeps_collective_speakers_available_for_manual_choice() {
        let (mut manuscript, mut request, voices) = fixture();
        manuscript.segments[4] = segment(5, Some("Class"), None);
        // The neighboring name would make the test model choose a female voice.
        manuscript.segments[4].script[0].text = "Good morning, Emma.".into();
        let decisions = suggest(&manuscript, &mut request, &voices, Some(&names())).unwrap();
        let class = decisions
            .iter()
            .find(|decision| decision.field == "role.class")
            .unwrap();
        assert_eq!(class.accepted(), None);
        assert!(!class.candidates.is_empty());
        assert!(!request.settings.role_voices.contains_key("class"));
    }

    #[test]
    fn uses_cast_notes_and_self_introductions_without_guessing_from_other_people() {
        let (mut manuscript, mut request, voices) = fixture();
        manuscript.segments[1] = segment(2, Some("Avery"), None);
        manuscript.segments[1].script[0].text = "I’m her older brother.".into();
        manuscript.segments[2] = segment(3, Some("Teacher Han"), None);
        manuscript.segments[2].script[0].text = "My sister is waiting upstairs.".into();
        manuscript.segments[3] = segment(4, Some("Alice"), Some(VoiceRole::Female));
        manuscript.segments[3].script[0].text = "I am their uncle.".into();
        manuscript.segments[4] = segment(5, Some("Rory"), None);
        manuscript
            .review
            .as_mut()
            .unwrap()
            .paragraphs
            .push(ReviewParagraph {
                number: 1,
                text: "录音角色：Rory（女）".into(),
                heading: false,
                centered: false,
                table: false,
                automatic_number: false,
                source_path: Vec::new(),
                marked_red: Vec::new(),
            });

        let decisions = suggest(&manuscript, &mut request, &voices, Some(&names())).unwrap();
        assert_eq!(request.settings.role_voices["avery"], XUNFEI_GEORGE);
        assert_eq!(request.settings.role_voices["rory"], FEMALE_ALT);
        for role in ["teacher han", "alice"] {
            assert!(!request.settings.role_voices.contains_key(role));
            assert!(
                decisions
                    .iter()
                    .any(|decision| decision.field == format!("role.{role}") && !decision.applied)
            );
        }
    }

    #[test]
    fn attaches_cast_attribution_to_the_named_speaker_and_handles_excluded_names() {
        let (mut manuscript, mut request, voices) = fixture();
        manuscript.segments[1] = segment(2, Some("Fenn Pine"), None);
        manuscript.segments[2] = segment(3, Some("Hale"), None);
        manuscript.segments[3] = segment(4, Some("Kerry Pike"), None);
        manuscript.segments[4] = segment(5, Some("Kerry East"), None);
        request.segments[4].included = false;
        let notes = [
            "Cast: Ms. Vale voices Fenn Pine. The other person is a boy.",
            "Cast: Fenn Pine (boy). Hale is a girl scout leader.",
            "Hale said, “It’s time. Kerry Pike is a boy.”",
            "Kerry 是附近学校的一名女生。",
        ];
        manuscript.review.as_mut().unwrap().paragraphs = notes
            .into_iter()
            .enumerate()
            .map(|(index, note)| ReviewParagraph {
                number: index as u32 + 1,
                text: note.into(),
                heading: false,
                centered: false,
                table: false,
                automatic_number: false,
                source_path: Vec::new(),
                marked_red: Vec::new(),
            })
            .collect();

        let decisions = suggest(&manuscript, &mut request, &voices, Some(&names())).unwrap();
        assert_eq!(request.settings.role_voices["fenn pine"], XUNFEI_GEORGE);
        for role in ["hale", "kerry pike"] {
            assert!(!request.settings.role_voices.contains_key(role));
            assert!(
                decisions
                    .iter()
                    .any(|decision| decision.field == format!("role.{role}") && !decision.applied)
            );
        }
    }

    #[test]
    fn waits_when_a_name_is_ambiguous_or_saved_voices_conflict() {
        let (mut manuscript, mut request, voices) = fixture();
        manuscript.segments[4] = segment(5, Some("Avery"), None);
        request
            .settings
            .role_voices
            .insert("alice".into(), FEMALE_ALT.into());
        request
            .settings
            .role_voices
            .insert("betty".into(), FEMALE_ALT.into());

        let decisions = suggest(&manuscript, &mut request, &voices, Some(&names())).unwrap();
        for role in ["alice", "avery", "betty"] {
            assert!(
                decisions
                    .iter()
                    .any(|decision| decision.field == format!("role.{role}") && !decision.applied)
            );
        }
        assert_eq!(request.settings.role_voices["alice"], FEMALE_ALT);
        assert_eq!(request.settings.role_voices["betty"], FEMALE_ALT);
        assert!(!request.settings.role_voices.contains_key("avery"));
    }
}
