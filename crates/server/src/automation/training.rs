//! 训练和离线评测直接使用应用的提示词、分词与换序判定。

use std::collections::{BTreeMap, HashSet};
use std::io::{self, BufRead, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::decision_readout::{CONTEXT_TOKENS, CONTRACT, Input, Task, Verdict};
use super::local_model::LocalModel;
use super::suggestions::Answer;
use crate::error::ServiceError;

#[derive(Deserialize, Serialize)]
struct Example {
    id: String,
    #[serde(flatten)]
    input: Input,
    #[serde(deserialize_with = "Option::deserialize")]
    expected: Option<String>,
}

impl Example {
    fn expected_index(&self) -> Result<Option<usize>> {
        ensure!(self.input.valid(), "样本 {} 的证据或候选无效", self.id);
        self.expected
            .as_ref()
            .map(|expected| {
                self.input
                    .options
                    .iter()
                    .position(|choice| &choice.id == expected)
                    .with_context(|| format!("样本 {} 的标签不在候选中", self.id))
            })
            .transpose()
    }
}

#[derive(Serialize)]
struct Rendered<'a> {
    id: &'a str,
    task: Task,
    contract: &'static str,
    context_tokens: usize,
    rotated: bool,
    rotation: usize,
    choice_answers: Vec<String>,
    prompt: String,
    answer: String,
}

#[derive(Default, Serialize)]
struct Counts {
    total: usize,
    exact: usize,
    correct_fill: usize,
    wrong_fill: usize,
    missed_fill: usize,
    correct_abstention: usize,
    inference_errors: usize,
    comparable_orders: usize,
    same_result: usize,
}

impl Counts {
    fn record(
        &mut self,
        expected: Option<usize>,
        first: &Result<Verdict, ServiceError>,
        second: &Result<Verdict, ServiceError>,
    ) {
        self.total += 1;
        let (Ok(first), Ok(second)) = (first, second) else {
            self.inference_errors += 1;
            return;
        };
        self.comparable_orders += 1;
        self.same_result += usize::from(first.index == second.index);
        match (expected, first.confirmed_by(second)) {
            (None, Answer::Unsure) => {
                self.exact += 1;
                self.correct_abstention += 1;
            }
            (Some(_), Answer::Unsure) => self.missed_fill += 1,
            (Some(expected), Answer::Selected { index, .. }) if expected == index => {
                self.exact += 1;
                self.correct_fill += 1;
            }
            (_, Answer::Selected { .. }) => self.wrong_fill += 1,
        }
    }
}

#[derive(Serialize)]
struct Report {
    contract: &'static str,
    model_sha256: String,
    cases_sha256: String,
    total: Counts,
    tasks: BTreeMap<Task, Counts>,
    errors: BTreeMap<String, usize>,
    cases: Vec<CaseResult>,
}

#[derive(Serialize)]
struct CaseResult {
    id: String,
    task: Task,
    expected: Option<String>,
    options: Vec<String>,
    orders: [Option<OrderResult>; 2],
}

#[derive(Serialize)]
struct OrderResult {
    selected: Option<usize>,
    confidence: f64,
    probabilities: Vec<f64>,
}

impl From<Verdict> for OrderResult {
    fn from(verdict: Verdict) -> Self {
        Self {
            selected: verdict.index,
            confidence: verdict.probability,
            probabilities: verdict.probabilities,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QualityGate {
    min_correct_fill: usize,
    max_wrong_fill: usize,
    #[serde(default)]
    tasks: BTreeMap<Task, TaskLimits>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskLimits {
    min_samples: usize,
    min_correct_fill: usize,
    max_wrong_fill: usize,
    #[serde(default)]
    max_missed_fill: Option<usize>,
}

impl QualityGate {
    fn check(&self, total: &Counts, tasks: &BTreeMap<Task, Counts>) -> Result<()> {
        ensure!(
            total.correct_fill >= self.min_correct_fill && total.wrong_fill <= self.max_wrong_fill,
            "模型没有达到指定的命中和错填目标"
        );
        for (task, limit) in &self.tasks {
            let count = tasks
                .get(task)
                .with_context(|| format!("缺少 {task:?} 评测样本"))?;
            ensure!(
                count.total >= limit.min_samples
                    && count.correct_fill >= limit.min_correct_fill
                    && count.wrong_fill <= limit.max_wrong_fill
                    && limit
                        .max_missed_fill
                        .is_none_or(|max| count.missed_fill <= max),
                "{task:?} 未达到验收条件"
            );
        }
        Ok(())
    }
}

pub(crate) fn run(args: &[String]) -> Result<()> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["render"] => render(false),
        ["render", "--all-orders"] => render(true),
        ["evaluate", runtime, model] => evaluate(Path::new(runtime), Path::new(model), None),
        ["evaluate", runtime, model, "--gate", gate] => {
            let limits = serde_json::from_reader(std::fs::File::open(gate)?)?;
            evaluate(Path::new(runtime), Path::new(model), Some(limits))
        }
        _ => bail!(
            "用法：wordtts-server --automation-model render [--all-orders] | evaluate <llama-server> <model.gguf> [--gate <limits.json>]，从标准输入读取 JSONL"
        ),
    }
}

fn read_examples() -> Result<Vec<Example>> {
    parse_examples(io::stdin().lock())
}

fn parse_examples(input: impl BufRead) -> Result<Vec<Example>> {
    let mut examples = Vec::new();
    let mut ids = HashSet::new();
    for (index, line) in input.lines().enumerate() {
        let line = line?;
        if !line.trim().is_empty() {
            let example: Example = serde_json::from_str(&line)
                .with_context(|| format!("读取第 {} 行判定样本", index + 1))?;
            ensure!(
                !example.id.trim().is_empty() && ids.insert(example.id.clone()),
                "第 {} 行样本编号为空或重复",
                index + 1
            );
            example.expected_index()?;
            examples.push(example);
        }
    }
    ensure!(!examples.is_empty(), "没有可用的判定样本");
    Ok(examples)
}

fn render(all_orders: bool) -> Result<()> {
    let examples = read_examples()?;
    let mut output = io::BufWriter::new(io::stdout().lock());
    for example in examples {
        let expected = example.expected_index()?;
        let orders = if all_orders {
            example.input.options.len()
        } else {
            2
        };
        for rotation in 0..orders {
            let prompt = example.input.render(rotation);
            let answer = prompt.answer(expected);
            let choice_answers = (0..example.input.options.len())
                .map(Some)
                .chain([None])
                .map(|index| prompt.answer(index))
                .collect();
            serde_json::to_writer(
                &mut output,
                &Rendered {
                    id: &example.id,
                    task: example.input.task,
                    contract: CONTRACT,
                    context_tokens: CONTEXT_TOKENS,
                    rotated: rotation != 0,
                    rotation,
                    choice_answers,
                    prompt: prompt.text,
                    answer,
                },
            )?;
            output.write_all(b"\n")?;
        }
    }
    output.flush()?;
    Ok(())
}

fn evaluate(runtime: &Path, model: &Path, gate: Option<QualityGate>) -> Result<()> {
    use sha2::{Digest, Sha256};

    let examples = read_examples()?;
    let cases_sha256 = Sha256::digest(serde_json::to_vec(&examples)?)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut report = Report {
        contract: CONTRACT,
        model_sha256: crate::speech::sha256_file(model)?,
        cases_sha256,
        total: Counts::default(),
        tasks: BTreeMap::new(),
        errors: BTreeMap::new(),
        cases: Vec::with_capacity(examples.len()),
    };
    let session = LocalModel::for_evaluation(runtime, model)?;
    let mut letter_ids = Default::default();
    let mut readout = session.readout(&mut letter_ids);
    for example in examples {
        let expected = example.expected_index()?;
        let first = readout.decide(&example.input.render(0));
        let second = readout.decide(&example.input.render(1));
        for result in [&first, &second] {
            if let Err(error) = result {
                *report.errors.entry(error.message.clone()).or_default() += 1;
            }
        }
        report.total.record(expected, &first, &second);
        report
            .tasks
            .entry(example.input.task)
            .or_default()
            .record(expected, &first, &second);
        report.cases.push(CaseResult {
            id: example.id,
            task: example.input.task,
            expected: example.expected,
            options: example
                .input
                .options
                .into_iter()
                .map(|choice| choice.id)
                .collect(),
            orders: [
                first.ok().map(OrderResult::from),
                second.ok().map(OrderResult::from),
            ],
        });
    }
    serde_json::to_writer_pretty(io::stdout().lock(), &report)?;
    println!();
    ensure!(
        report.total.inference_errors == 0,
        "部分样本推理失败，请查看评测报告"
    );
    if let Some(gate) = gate {
        gate.check(&report.total, &report.tasks)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicate_examples_and_misspelled_limits() {
        let row = r#"{"id":"case-1","task":"voice","evidence":"朗读者为女性","options":[{"id":"f","label":"女"},{"id":"m","label":"男"}],"expected":"f"}"#;
        assert!(parse_examples(row.as_bytes()).is_ok());
        let repeated = format!("{row}\n{row}");
        assert!(parse_examples(repeated.as_bytes()).is_err());
        assert!(parse_examples(row.replace("case-1", " ").as_bytes()).is_err());
        assert!(
            serde_json::from_str::<QualityGate>(
                r#"{"min_correct_fill":1,"max_wrong_fill":0,"task":{}}"#
            )
            .is_err()
        );
    }
    #[test]
    fn a_good_total_cannot_hide_a_missing_or_regressing_field() {
        let gate:QualityGate=serde_json::from_str(r#"{"min_correct_fill":10,"max_wrong_fill":4,"tasks":{"voice":{"min_samples":4,"min_correct_fill":3,"max_wrong_fill":0}}}"#).unwrap();
        let total = Counts {
            total: 100,
            correct_fill: 98,
            wrong_fill: 1,
            ..Default::default()
        };
        let mut tasks = BTreeMap::new();
        assert!(gate.check(&total, &tasks).is_err());
        tasks.insert(
            Task::Voice,
            Counts {
                total: 4,
                correct_fill: 3,
                wrong_fill: 1,
                ..Default::default()
            },
        );
        assert!(gate.check(&total, &tasks).is_err());
        tasks.get_mut(&Task::Voice).unwrap().wrong_fill = 0;
        gate.check(&total, &tasks).unwrap();
    }
}
