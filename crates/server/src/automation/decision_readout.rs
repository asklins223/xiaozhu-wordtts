//! Jev-Style 的裸补全协议。只在完整的候选字母分布中读出判定。

use serde::Deserialize;
use serde_json::json;

use super::suggestions::Answer;
use crate::error::ServiceError;

const HEADER: &str = "You are a decision function. Read the state, then answer the question by choosing exactly one option.";
const ABSTAIN_LABEL: &str = "信息不足或有歧义，待确认";
const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const MIN_CONFIDENCE: f64 = 0.6;
const PROBABILITY_WINDOWS: [u32; 4] = [64, 256, 1024, 4096];

struct Verdict {
    index: Option<usize>,
    probability: f64,
}

impl Verdict {
    fn passes_threshold(&self) -> bool {
        self.index.is_some() && self.probability >= MIN_CONFIDENCE
    }

    fn confirmed_by(&self, second: &Self) -> Answer {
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
    top_logprobs: Vec<TokenLogprob>,
}

#[derive(Deserialize)]
struct TokenLogprob {
    id: u32,
    logprob: Option<f64>,
}

#[derive(Deserialize)]
struct Tokenize {
    tokens: Vec<u32>,
}

pub(super) struct Readout<'a> {
    agent: &'a ureq::Agent,
    base: &'a str,
    key: &'a str,
    letter_ids: &'a mut Vec<u32>,
}

impl<'a> Readout<'a> {
    pub(super) fn new(
        agent: &'a ureq::Agent,
        base: &'a str,
        key: &'a str,
        letter_ids: &'a mut Vec<u32>,
    ) -> Self {
        Self {
            agent,
            base,
            key,
            letter_ids,
        }
    }

    pub(super) fn choose(
        &mut self,
        instruction: &str,
        evidence: &str,
        options: &[&str],
    ) -> Result<Answer, ServiceError> {
        if !(2..LETTERS.len()).contains(&options.len())
            || options.iter().enumerate().any(|(index, label)| {
                label.trim().is_empty()
                    || *label == ABSTAIN_LABEL
                    || options[..index].contains(label)
            })
        {
            return Ok(Answer::Unsure);
        }
        let mut order: Vec<_> = (0..options.len()).map(Some).chain([None]).collect();
        self.tokenize_letters(order.len())?;
        let first = self.decide(instruction, evidence, options, &order)?;
        if !first.passes_threshold() {
            return Ok(Answer::Unsure);
        }
        // 待确认也换一个位置。两次都达到阈值，且指回同一个业务候选，才采用。
        order.rotate_left(1);
        let second = self.decide(instruction, evidence, options, &order)?;
        Ok(first.confirmed_by(&second))
    }

    fn decide(
        &self,
        instruction: &str,
        evidence: &str,
        options: &[&str],
        order: &[Option<usize>],
    ) -> Result<Verdict, ServiceError> {
        let lines: Vec<String> = order
            .iter()
            .zip(LETTERS)
            .map(|(index, letter)| {
                let label = index.map_or(ABSTAIN_LABEL, |index| options[index]);
                format!("{}. {label}", *letter as char)
            })
            .collect();
        let prompt = format!(
            "{HEADER}\n\n[State]\n{}\n\n[Question]\n{instruction}\n\n[Options]\n{}\n\nAnswer:",
            evidence.trim(),
            lines.join("\n")
        );
        let logits = self.candidate_logits(&prompt, &self.letter_ids[..order.len()])?;
        let (best, highest) = logits
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .expect("validated candidate count");
        let normalizer: f64 = logits.iter().map(|value| (value - highest).exp()).sum();
        Ok(Verdict {
            index: order[best],
            probability: 1.0 / normalizer,
        })
    }

    fn tokenize_letters(&mut self, count: usize) -> Result<(), ServiceError> {
        for letter in &LETTERS[self.letter_ids.len().min(count)..count] {
            let tokens: Tokenize = self.post(
                "/tokenize",
                json!({"content": format!(" {}", *letter as char), "add_special": false}),
            )?;
            match tokens.tokens.as_slice() {
                [single] if !self.letter_ids.contains(single) => self.letter_ids.push(*single),
                _ => return Err(ServiceError::conflict("本机判定模型的选项格式不受支持")),
            }
        }
        Ok(())
    }

    fn candidate_logits(&self, prompt: &str, ids: &[u32]) -> Result<Vec<f64>, ServiceError> {
        for window in PROBABILITY_WINDOWS {
            let completion: Completion = self.post(
                "/completion",
                json!({
                    "prompt": prompt,
                    "n_predict": 1,
                    "temperature": -1.0,
                    "n_probs": window,
                    "post_sampling_probs": false,
                    "cache_prompt": false,
                    "repeat_penalty": 1.0,
                    "presence_penalty": 0.0,
                    "frequency_penalty": 0.0,
                }),
            )?;
            if completion.truncated {
                return Err(ServiceError::conflict("本机判定模型未读完文稿证据"));
            }
            let Some(position) = completion.completion_probabilities.first() else {
                break;
            };
            let logits = ids
                .iter()
                .map(|id| {
                    position
                        .top_logprobs
                        .iter()
                        .find(|entry| entry.id == *id)
                        .and_then(|entry| entry.logprob)
                        .filter(|value| value.is_finite())
                })
                .collect::<Option<Vec<_>>>();
            if let Some(logits) = logits {
                return Ok(logits);
            }
        }
        Err(ServiceError::conflict("本机判定模型未返回完整候选概率"))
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
    fn requires_the_same_confident_choice_in_both_orders() {
        let verdict = |index, probability| Verdict { index, probability };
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
    fn parses_native_llama_cpp_log_probabilities() {
        let tokenize: Tokenize = serde_json::from_str(r#"{"tokens":[357]}"#).unwrap();
        assert_eq!(tokenize.tokens, vec![357]);
        let completion: Completion = serde_json::from_str(
            r#"{"truncated":false,"completion_probabilities":[{"top_logprobs":[
                {"id":417,"token":" B","bytes":[32,66],"logprob":-0.10524478554725647},
                {"id":533,"token":" U","bytes":[32,85],"logprob":-3.091040849685669},
                {"id":357,"token":" A","bytes":[32,65],"logprob":-3.793503999710083}
            ]}]}"#,
        )
        .unwrap();
        assert!(!completion.truncated);
        let top = &completion.completion_probabilities[0].top_logprobs;
        assert_eq!(top.len(), 3);
        assert_eq!(top[0].id, 417);
        assert!((top[0].logprob.unwrap() + 0.10524478554725647).abs() < 1e-12);
    }
}
