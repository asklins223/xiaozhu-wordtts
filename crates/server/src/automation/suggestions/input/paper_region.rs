use wordtts_protocol::{PaperChoice, PaperConfig, PaperOptions};

use super::{Answer, Candidate, Catalog, Decider, Decision, Task, key};
use crate::error::ServiceError;

pub(super) fn suggest(
    config: &mut PaperConfig,
    options: &PaperOptions,
    evidence: &str,
    decider: Option<&dyn Decider>,
    fill_district: bool,
) -> Result<Vec<Decision>, ServiceError> {
    let mut decisions = Vec::new();
    let normalized = key(evidence);
    let named: Vec<_> = options
        .provinces
        .iter()
        .filter(|province| normalized.contains(&key(&province.choice.label)))
        .collect();
    if config.province_id.is_empty() && config.city_id.is_empty() && !named.is_empty() {
        let decision = Decision::rank(
            "paper.province".into(),
            Catalog::Paper,
            named
                .iter()
                .map(|province| Candidate::new(&province.choice.id, &province.choice.label, 100))
                .collect(),
            evidence,
        );
        let Some(province) = decision.accepted().and_then(|id| options.province(id)) else {
            return Ok(vec![decision]);
        };
        config.province_id.clone_from(&province.choice.id);
        config.province_label.clone_from(&province.choice.label);
        decisions.push(decision);
    }
    if config.city_id.is_empty() {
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
            .collect();
        let matched: Vec<usize> = cities
            .iter()
            .enumerate()
            .filter(|(_, (province, city))| mentioned_city(&normalized, &province.choice, city))
            .map(|(index, _)| index)
            .collect();
        let mut picked = match matched.as_slice() {
            [index] => Some(*index),
            _ => None,
        };
        if picked.is_none()
            && (2..=8).contains(&matched.len())
            && let Some(decider) = decider
        {
            let labels: Vec<&str> = matched
                .iter()
                .map(|index| cities[*index].1.label.as_str())
                .collect();
            match decider.choose(Task::City, evidence, &labels, false) {
                Ok(Answer::Option(index)) => picked = Some(matched[index]),
                Ok(Answer::Unsure | Answer::Sync) => {}
                Err(error) => eprintln!("本机模型未能判断城市，保留地区待选：{error}"),
            }
        }
        let decision = Decision::rank(
            "paper.city".into(),
            Catalog::Paper,
            cities
                .iter()
                .enumerate()
                .map(|(index, (_, city))| {
                    Candidate::new(
                        &city.id,
                        &city.label,
                        if picked == Some(index) { 100 } else { 0 },
                    )
                })
                .collect(),
            evidence,
        );
        if let Some((province, city)) = picked.and_then(|index| cities.get(index).copied()) {
            config.province_id.clone_from(&province.choice.id);
            config.province_label.clone_from(&province.choice.label);
            config.city_id.clone_from(&city.id);
            config.city_label.clone_from(&city.label);
        }
        decisions.push(decision);
    }
    if fill_district
        && let Some(city) = options
            .province(&config.province_id)
            .and_then(|province| province.city(&config.city_id))
        && let Some(district) = attached_district(&normalized, &city.choice, &city.districts)
    {
        config.district_ids.push(district.id.clone());
        config.district_labels.push(district.label.clone());
        decisions.push(Decision::rank(
            "paper.districts".into(),
            Catalog::Paper,
            vec![Candidate::new(&district.id, &district.label, 100)],
            evidence,
        ));
    }
    Ok(decisions)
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
