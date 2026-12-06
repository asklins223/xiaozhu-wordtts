use wordtts_protocol::{PaperChoice, PaperConfig, PaperOptions};

use super::{Candidate, Catalog, Decision, Model, key, text_score};

pub(super) fn suggest(
    config: &mut PaperConfig,
    options: &PaperOptions,
    evidence: &str,
    model: Option<&Model>,
    fill_district: bool,
) -> Vec<Decision> {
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
            None,
            evidence,
        );
        let Some(province) = decision.accepted().and_then(|id| options.province(id)) else {
            return vec![decision];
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
        let decision = Decision::rank(
            "paper.city".into(),
            Catalog::Paper,
            cities
                .iter()
                .map(|(province, city)| {
                    let label = city.label.trim_end_matches('市');
                    let province_name = key(&province.choice.label);
                    // “吉林省”本身不能证明选择了吉林市。直辖市的省市标签一致。
                    let score = if province.choice.label != city.label
                        && province_name.starts_with(label)
                    {
                        text_score(model, &normalized.replace(&province_name, ""), label, false)
                    } else {
                        text_score(model, &normalized, label, false)
                    };
                    Candidate::new(&city.id, &city.label, score)
                })
                .collect(),
            model,
            evidence,
        );
        if let Some((province, city)) = decision
            .accepted()
            .and_then(|id| cities.iter().find(|(_, city)| city.id == id))
        {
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
            None,
            evidence,
        ));
    }
    decisions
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
