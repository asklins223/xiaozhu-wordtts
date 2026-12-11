use wordtts_protocol::{PaperChoice, PaperConfig, PaperOptions};

use super::{Answer, Candidate, Catalog, Decider, Decision, Task, key};

pub(super) fn suggest(
    config: &mut PaperConfig,
    options: &PaperOptions,
    sources: &[&str],
    infer_city: bool,
    decider: Option<&dyn Decider>,
    fill_district: bool,
) -> Vec<Decision> {
    let mut decisions = Vec::new();
    let evidence = sources.join("\n");
    let normalized: Vec<_> = sources.iter().map(|source| key(source)).collect();
    if config.city_id.is_empty() {
        let named: Vec<_> = options
            .provinces
            .iter()
            .filter(|province| {
                let label = key(&province.choice.label);
                normalized.iter().any(|source| source.contains(&label))
            })
            .collect();
        let cities: Vec<_> = options
            .provinces
            .iter()
            .filter(|province| {
                config.province_id.is_empty() || province.choice.id == config.province_id
            })
            .flat_map(|province| {
                province
                    .cities
                    .iter()
                    .map(move |city| (province, &city.choice))
            })
            .filter(|(province, city)| {
                normalized
                    .iter()
                    .any(|source| mentioned_city(source, &province.choice, city))
            })
            .collect();
        let mut individually_named = normalized.iter().filter_map(|source| {
            let mut found = cities
                .iter()
                .filter(|(province, city)| mentioned_city(source, &province.choice, city));
            let (_, city) = found.next()?;
            found.next().is_none().then_some(&city.id)
        });
        let conflicting_titles = individually_named
            .next()
            .is_some_and(|first| individually_named.any(|id| id != first));
        let conflicting_province = named.len() > 1
            || named.first().is_some_and(|named| {
                !cities.is_empty()
                    && !cities
                        .iter()
                        .any(|(province, _)| province.choice.id == named.choice.id)
            });
        let mut model_answer = None;
        let selected = match cities.as_slice() {
            [(province, city)] if !conflicting_province => Some((*province, *city)),
            _ if !conflicting_titles
                && !conflicting_province
                && infer_city
                && (2..=8).contains(&cities.len()) =>
            {
                if let Some(decider) = decider {
                    let labels: Vec<_> =
                        cities.iter().map(|(_, city)| city.label.as_str()).collect();
                    match decider.choose(Task::City, &evidence, &labels) {
                        Ok(answer) => model_answer = Some(answer),
                        Err(error) => eprintln!("本机判定模型未能判断考区：{error}"),
                    }
                }
                match model_answer {
                    Some(Answer::Selected { index, .. }) => {
                        cities.get(index).copied().filter(|(province, _)| {
                            named
                                .first()
                                .is_none_or(|named| province.choice.id == named.choice.id)
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((province, city)) = selected {
            config.province_id.clone_from(&province.choice.id);
            config.province_label.clone_from(&province.choice.label);
            config.city_id.clone_from(&city.id);
            config.city_label.clone_from(&city.label);
        } else if config.province_id.is_empty()
            && !conflicting_province
            && let [province] = named.as_slice()
        {
            config.province_id.clone_from(&province.choice.id);
            config.province_label.clone_from(&province.choice.label);
            decisions.push(Decision::rank(
                "paper.province".into(),
                Catalog::Paper,
                vec![Candidate::new(
                    &province.choice.id,
                    &province.choice.label,
                    100,
                )],
                &evidence,
            ));
        }

        if !cities.is_empty() {
            let mut decision = Decision::rank(
                "paper.city".into(),
                Catalog::Paper,
                cities
                    .iter()
                    .map(|(_, city)| {
                        Candidate::new(
                            &city.id,
                            &city.label,
                            if selected.is_some_and(|(_, selected)| selected.id == city.id) {
                                100
                            } else {
                                0
                            },
                        )
                    })
                    .collect(),
                &evidence,
            );
            match model_answer {
                Some(Answer::Selected { confidence, .. }) if decision.applied => {
                    decision.attribute_to_model(Some(confidence));
                }
                Some(_) => decision.attribute_to_model(None),
                None if !decision.applied => {
                    decision.suggested = None;
                    decision.confidence = None;
                }
                None => {}
            }
            decisions.push(decision);
        }
    }
    if fill_district
        && let Some(city) = options
            .province(&config.province_id)
            .and_then(|province| province.city(&config.city_id))
        && let Some(district) = attached_district(&key(&evidence), &city.choice, &city.districts)
    {
        config.district_ids.push(district.id.clone());
        config.district_labels.push(district.label.clone());
        decisions.push(Decision::rank(
            "paper.districts".into(),
            Catalog::Paper,
            vec![Candidate::new(&district.id, &district.label, 100)],
            &evidence,
        ));
    }
    decisions
}

fn mentioned_city(evidence: &str, province: &PaperChoice, city: &PaperChoice) -> bool {
    let label = city.label.trim_end_matches('市');
    let name = key(label);
    if name.is_empty() {
        return false;
    }
    let province_name = key(&province.label);
    // “吉林省”本身不能证明选择了吉林市。直辖市的省市标签一致。
    if province.label != city.label && province_name.starts_with(&name) {
        evidence.replace(&province_name, "").contains(&name)
    } else {
        evidence.contains(&name)
    }
}

fn attached_district<'a>(
    evidence: &str,
    city: &PaperChoice,
    choices: &'a [PaperChoice],
) -> Option<&'a PaperChoice> {
    let full_city = key(&city.label);
    let short_city = full_city.trim_end_matches('市');
    let mut matches = choices.iter().filter(|district| {
        let label = key(&district.label);
        label.chars().count() >= 3
            && label != "市辖区"
            && (evidence.contains(&format!("{full_city}{label}"))
                || evidence.contains(&format!("{short_city}{label}")))
    });
    let district = matches.next()?;
    matches.next().is_none().then_some(district)
}
