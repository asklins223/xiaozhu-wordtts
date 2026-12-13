//! 在 Qwen3.5 的对话边界内只读出完整的候选字母分布。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::suggestions::Answer;
use crate::error::ServiceError;

const SYSTEM: &str = "你是 WordTTS 的录入判定员。阅读文稿证据，按判断要求选择一个候选，只输出候选字母。证据不足或矛盾时选择";
const ABSTAIN_LABEL: &str = "信息不足或有歧义，待确认";
const LETTERS: &[u8] = b"ABCDEFGH";
const ABSTAIN: u8 = b'U';
const MIN_CONFIDENCE: f64 = 0.6;
const CANDIDATE_LOGIT_OFFSET: f64 = 100.0;
pub(crate) const CONTRACT: &str = "wordtts-decision-v3";
pub(super) const CONTEXT_TOKENS: usize = 4096;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Task {
    Voice,
    City,
    Grade,
    PaperCategory,
    PaperType,
    PaperTemplate,
}

impl Task {
    fn alphabet(self) -> (&'static [u8], u8) {
        // Distinct output rows let the paper tasks train without changing the
        // decisions for voices, regions, grades or templates.
        match self {
            Self::PaperCategory => (b"IJ", b'V'),
            Self::PaperType => (b"KLM", b'W'),
            _ => (LETTERS, ABSTAIN),
        }
    }

    fn instruction(self) -> &'static str {
        match self {
            Self::Voice => {
                "判断目标说话者的配音性别。把人物描述归给正确的人。单凭台词提及别人、配音演员的称谓或有矛盾的资料无法判断。只有姓名时，常用性别不明确就待确认。"
            }
            Self::City => {
                "填写试卷适用的地级市。以文稿的考区或明确的录入要求为准。正文地点、作者驻地和旧记录不能单独确定考区。"
            }
            Self::Grade => {
                "填写试卷面向的一个年级。检查文件名、题头或明确的录入要求。理解汉字、阿拉伯数字、G 和 Grade 简写。若写了不同年级且没有哪一项适用的依据，待确认。"
            }
            Self::PaperCategory => {
                "判断试卷分类。已解析的同一套试卷有两种以上不同题型，选听说考试。每套都是同一种题型，选题型专项。题头明确说明整卷或单项练习时可作补充依据。只有册别、单元号或套号，或者标题与大题冲突，选待确认。"
            }
            Self::PaperType => {
                "判断整卷类型。先看题头或录入声明的考试时段。期末选期末模拟题。期中、阶段、月考、周测，或横跨不同单元（例如 U1-U4、Us1-4、Units 1 to 4），选阶段测试题。单一单元选单元测试题，U5-2 里的 -2 是套号。没有范围依据或证据冲突时选待确认。"
            }
            Self::PaperTemplate => {
                "从已按地区、年级和题型筛选的候选中，选择最适合这份文稿的乐学模板。结合文稿标题、教材册别单元和题型结构。若证据无法区分候选，选择待确认。"
            }
        }
    }
}

/// 同一份输入用于线上判定、采集、训练和离线评测。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Input {
    pub(super) task: Task,
    pub(super) evidence: String,
    pub(super) options: Vec<Choice>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Choice {
    pub(super) id: String,
    pub(super) label: String,
}

impl Input {
    pub(super) fn new<'a>(
        task: Task,
        evidence: &str,
        options: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Option<Self> {
        let input = Self {
            task,
            evidence: evidence.trim().into(),
            options: options
                .into_iter()
                .map(|(id, label)| Choice {
                    id: id.into(),
                    label: label.trim().into(),
                })
                .collect(),
        };
        input.valid().then_some(input)
    }

    pub(super) fn valid(&self) -> bool {
        !self.evidence.trim().is_empty()
            && (2..=self.task.alphabet().0.len()).contains(&self.options.len())
            && self.options.iter().enumerate().all(|(index, choice)| {
                !choice.id.trim().is_empty()
                    && !choice.label.trim().is_empty()
                    && !choice.label.contains(['\n', '\r'])
                    && choice.label != ABSTAIN_LABEL
                    && self.options[..index]
                        .iter()
                        .all(|other| other.id != choice.id && other.label != choice.label)
            })
    }

    pub(super) fn render(&self, rotation: usize) -> Prompt {
        let mut order: Vec<_> = (0..self.options.len()).collect();
        order.rotate_left(rotation);
        let (alphabet, abstain) = self.task.alphabet();
        let letters = &alphabet[..order.len()];
        let mut lines: Vec<_> = order
            .iter()
            .zip(letters)
            .map(|(&index, &letter)| {
                format!(
                    "{}. {}",
                    letter as char,
                    self.options[index].label.replace('<', "＜")
                )
            })
            .collect();
        let abstain_text = abstain as char;
        lines.push(format!("{abstain_text}. {ABSTAIN_LABEL}"));
        Prompt {
            text: format!(
                "<|im_start|>system\n{SYSTEM} {abstain_text}。<|im_end|>\n<|im_start|>user\n\
                 【文稿证据】\n{}\n\n【判断要求】\n{}\n\n【可用候选】\n{}\n\n\
                 请只输出最符合证据的候选字母。<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\nAnswer:",
                self.evidence.trim().replace('<', "＜"),
                self.task.instruction(),
                lines.join("\n")
            ),
            order,
            letters,
            abstain,
        }
    }
}

pub(super) struct Prompt {
    pub(super) text: String,
    order: Vec<usize>,
    letters: &'static [u8],
    abstain: u8,
}

impl Prompt {
    pub(super) fn answer(&self, index: Option<usize>) -> String {
        let letter = index.map_or(self.abstain, |index| {
            self.letters[self
                .order
                .iter()
                .position(|&item| item == index)
                .expect("valid choice index")]
        });
        letter_text(letter)
    }
}

fn letter_text(letter: u8) -> String {
    format!(" {}", letter as char)
}

pub(super) struct Verdict {
    pub(super) index: Option<usize>,
    pub(super) probability: f64,
    /// In original business choice order, followed by abstention.
    pub(super) probabilities: Vec<f64>,
}

impl Verdict {
    fn passes_threshold(&self) -> bool {
        self.index.is_some() && self.probability >= MIN_CONFIDENCE
    }

    pub(super) fn confirmed_by(&self, second: &Self) -> Answer {
        match self.index {
            Some(index)
                if self.passes_threshold()
                    && second.passes_threshold()
                    && second.index == Some(index) =>
            {
                Answer::Selected {
                    index,
                    confidence: (self.probability.min(second.probability) * 100.0).round() as u8,
                }
            }
            _ => Answer::Unsure,
        }
    }
}

#[derive(Deserialize)]
struct Completion {
    #[serde(default)]
    truncated: bool,
    #[serde(alias = "probs")]
    completion_probabilities: Vec<Position>,
}

#[derive(Deserialize)]
struct Position {
    top_probs: Vec<TokenProbability>,
}

#[derive(Deserialize)]
struct TokenProbability {
    id: u32,
    prob: f64,
}

impl Position {
    fn probabilities(&self, ids: &[u32]) -> Option<Vec<f64>> {
        if self.top_probs.len() != ids.len() {
            return None;
        }
        let probabilities: Vec<_> = ids
            .iter()
            .map(|id| {
                self.top_probs
                    .iter()
                    .find(|entry| entry.id == *id)
                    .map(|entry| entry.prob)
                    .filter(|value| (0.0..=1.0).contains(value))
            })
            .collect::<Option<_>>()?;
        ((probabilities.iter().sum::<f64>() - 1.0).abs() < 1e-4).then_some(probabilities)
    }
}

#[derive(Deserialize)]
struct Tokenize {
    tokens: Vec<u32>,
}

pub(super) struct Readout<'a> {
    agent: &'a ureq::Agent,
    base: &'a str,
    key: &'a str,
    letter_ids: &'a mut HashMap<u8, u32>,
}

impl<'a> Readout<'a> {
    pub(super) fn new(
        agent: &'a ureq::Agent,
        base: &'a str,
        key: &'a str,
        letter_ids: &'a mut HashMap<u8, u32>,
    ) -> Self {
        Self {
            agent,
            base,
            key,
            letter_ids,
        }
    }

    pub(super) fn choose(&mut self, input: &Input) -> Result<Answer, ServiceError> {
        let first = self.decide(&input.render(0))?;
        if !first.passes_threshold() {
            return Ok(Answer::Unsure);
        }
        let second = self.decide(&input.render(1))?;
        Ok(first.confirmed_by(&second))
    }

    pub(super) fn decide(&mut self, prompt: &Prompt) -> Result<Verdict, ServiceError> {
        let ids = prompt
            .letters
            .iter()
            .copied()
            .chain([prompt.abstain])
            .map(|letter| self.tokenize_letter(letter))
            .collect::<Result<Vec<_>, _>>()?;
        let tokenized: Tokenize = self.post(
            "/tokenize",
            json!({"content": prompt.text, "add_special": true, "parse_special": true}),
        )?;
        if tokenized.tokens.len() >= CONTEXT_TOKENS {
            return Err(ServiceError::conflict(
                "文稿证据超出本机判定模型的上下文长度",
            ));
        }
        let probabilities = self.candidate_probabilities(&prompt.text, &ids)?;
        let (best, &probability) = probabilities
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .expect("validated candidate count");
        let mut by_choice = vec![0.0; probabilities.len()];
        for (&index, &score) in prompt.order.iter().zip(&probabilities) {
            by_choice[index] = score;
        }
        by_choice[prompt.order.len()] = probabilities[prompt.order.len()];
        Ok(Verdict {
            index: prompt.order.get(best).copied(),
            probability,
            probabilities: by_choice,
        })
    }

    fn tokenize_letter(&mut self, letter: u8) -> Result<u32, ServiceError> {
        if let Some(&id) = self.letter_ids.get(&letter) {
            return Ok(id);
        }
        let tokens: Tokenize = self.post(
            "/tokenize",
            json!({"content": letter_text(letter), "add_special": false}),
        )?;
        match tokens.tokens.as_slice() {
            [id] if !self.letter_ids.values().any(|other| other == id) => {
                self.letter_ids.insert(letter, *id);
                Ok(*id)
            }
            _ => Err(ServiceError::conflict("本机判定模型的选项格式不受支持")),
        }
    }

    fn candidate_probabilities(&self, prompt: &str, ids: &[u32]) -> Result<Vec<f64>, ServiceError> {
        // 对候选加相同的 logit 偏移，使 top-k 保留这些 token，候选之间的赔率不变。
        let biases: Vec<_> = ids
            .iter()
            .map(|id| json!([id, CANDIDATE_LOGIT_OFFSET]))
            .collect();
        let completion: Completion = self.post(
            "/completion",
            json!({
                "prompt": prompt,
                "n_predict": 1,
                "n_probs": ids.len(),
                "temperature": 1.0,
                "seed": 60317,
                "samplers": ["top_k"],
                "top_k": ids.len(),
                "logit_bias": biases,
                "post_sampling_probs": true,
                "cache_prompt": false,
            }),
        )?;
        if completion.truncated {
            return Err(ServiceError::conflict("本机判定模型未读完文稿证据"));
        }
        completion
            .completion_probabilities
            .first()
            .and_then(|position| position.probabilities(ids))
            .ok_or_else(|| ServiceError::conflict("本机判定模型未返回完整候选概率"))
    }

    fn post<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        payload: serde_json::Value,
    ) -> Result<T, ServiceError> {
        let response = self
            .agent
            .post(format!("{}{path}", self.base))
            .header("Authorization", format!("Bearer {}", self.key))
            .send_json(payload)
            .map_err(ServiceError::internal)?;
        response
            .into_body()
            .with_config()
            .limit(4 * 1024 * 1024)
            .read_json()
            .map_err(ServiceError::internal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendering_rotates_candidates_and_keeps_the_abstention_token() {
        let input = Input::new(
            Task::Grade,
            "文件名：七上月考",
            [("7", "七年级"), ("8", "八年级"), ("9", "九年级")],
        )
        .unwrap();
        let first = input.render(0);
        let second = input.render(1);
        let third = input.render(2);
        assert!(
            first
                .text
                .contains("【可用候选】\nA. 七年级\nB. 八年级\nC. 九年级\nU. ")
        );
        assert!(
            second
                .text
                .contains("【可用候选】\nA. 八年级\nB. 九年级\nC. 七年级\nU. ")
        );
        assert!(
            third
                .text
                .contains("【可用候选】\nA. 九年级\nB. 七年级\nC. 八年级\nU. ")
        );
        assert!(first.text.starts_with("<|im_start|>system\n"));
        assert!(
            first
                .text
                .ends_with("<|im_start|>assistant\n<think>\n\n</think>\n\nAnswer:")
        );
        assert_eq!(first.answer(Some(0)), " A");
        assert_eq!(second.answer(Some(0)), " C");
        assert_eq!(third.answer(Some(0)), " B");
        assert_eq!(second.answer(None), " U");
    }

    #[test]
    fn paper_fields_have_independent_answer_tokens() {
        let category = Input::new(
            Task::PaperCategory,
            "已解析的大题：模仿朗读",
            [("practice", "题型专项"), ("exam", "听说考试")],
        )
        .unwrap();
        let paper_type = Input::new(
            Task::PaperType,
            "题头：外研八上-Us1-4",
            [
                ("1", "阶段测试题"),
                ("2", "期末模拟题"),
                ("3", "单元测试题"),
            ],
        )
        .unwrap();
        assert_eq!(category.render(0).answer(Some(0)), " I");
        assert_eq!(category.render(1).answer(Some(0)), " J");
        assert_eq!(category.render(1).answer(None), " V");
        assert_eq!(paper_type.render(2).answer(Some(0)), " L");
        assert_eq!(paper_type.render(2).answer(None), " W");
    }

    #[test]
    fn requires_the_same_confident_choice_in_both_orders() {
        let verdict = |index, probability| Verdict {
            index,
            probability,
            probabilities: Vec::new(),
        };
        let first = verdict(Some(1), 0.9);
        for second in [
            verdict(Some(1), 0.4),
            verdict(Some(0), 0.9),
            verdict(None, 0.9),
        ] {
            assert!(matches!(first.confirmed_by(&second), Answer::Unsure));
        }
        assert!(matches!(
            first.confirmed_by(&verdict(Some(1), 0.71)),
            Answer::Selected {
                index: 1,
                confidence: 71
            }
        ));
    }

    #[test]
    fn parses_only_a_complete_candidate_distribution() {
        let tokenize: Tokenize = serde_json::from_str(r#"{"tokens":[357]}"#).unwrap();
        assert_eq!(tokenize.tokens, vec![357]);
        let completion: Completion = serde_json::from_str(
            r#"{"truncated":false,"completion_probabilities":[{"top_probs":[
                {"id":417,"token":" B","bytes":[32,66],"prob":0.9},
                {"id":533,"token":" U","bytes":[32,85],"prob":0.08},
                {"id":357,"token":" A","bytes":[32,65],"prob":0.02}
            ]}]}"#,
        )
        .unwrap();
        assert!(!completion.truncated);
        let top = &completion.completion_probabilities[0];
        assert_eq!(
            top.probabilities(&[357, 417, 533]),
            Some(vec![0.02, 0.9, 0.08])
        );
        assert_eq!(top.probabilities(&[357, 417, 600]), None);
        assert_eq!(top.probabilities(&[357, 417]), None);
    }
}
