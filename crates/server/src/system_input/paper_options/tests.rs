use std::collections::HashSet;

use wordtts_protocol::{PaperChoice, PaperCity, PaperProvince, PaperStage};

use super::*;

fn province<'a>(options: &'a PaperOptions, id: &str) -> &'a PaperProvince {
    options
        .provinces
        .iter()
        .find(|province| province.choice.id == id)
        .unwrap_or_else(|| panic!("缺少省级节点 {id}"))
}

fn city<'a>(province: &'a PaperProvince, id: &str) -> &'a PaperCity {
    province
        .cities
        .iter()
        .find(|city| city.choice.id == id)
        .unwrap_or_else(|| panic!("{} 缺少市级节点 {id}", province.choice.label))
}

fn districts_named<'a>(city: &'a PaperCity, label: &str) -> Vec<&'a PaperChoice> {
    city.districts
        .iter()
        .filter(|district| district.label == label)
        .collect()
}

fn district_pairs(city: &PaperCity) -> Vec<(&str, &str)> {
    city.districts
        .iter()
        .map(|district| (district.id.as_str(), district.label.as_str()))
        .collect()
}

fn stage_grades(stage: &PaperStage) -> Vec<(&str, &str)> {
    stage
        .grades
        .iter()
        .map(|grade| (grade.id.as_str(), grade.label.as_str()))
        .collect()
}

#[test]
fn snapshot_keeps_every_region_from_the_old_version() {
    let options = options().unwrap();
    assert_eq!(options.provinces.len(), 31);
    assert_eq!(
        options
            .provinces
            .iter()
            .map(|province| province.cities.len())
            .sum::<usize>(),
        341
    );
    assert_eq!(
        options
            .provinces
            .iter()
            .flat_map(|province| &province.cities)
            .map(|city| city.districts.len())
            .sum::<usize>(),
        3042
    );
    let mut ids = HashSet::new();
    for province in &options.provinces {
        assert!(!province.choice.label.is_empty());
        assert!(ids.insert(province.choice.id.as_str()), "省级 ID 重复");
        for city in &province.cities {
            assert!(!city.choice.label.is_empty());
            assert!(ids.insert(city.choice.id.as_str()), "市级 ID 重复");
            for district in &city.districts {
                assert!(!district.label.is_empty());
                assert!(ids.insert(district.id.as_str()), "区县 ID 重复");
            }
        }
    }
    assert_eq!(ids.len(), 3414);
}

#[test]
fn guangdong_shenzhen_branch_matches_the_old_snapshot() {
    let options = options().unwrap();
    let guangdong = province(options, "440000");
    assert_eq!(guangdong.choice.label, "广东省");
    assert_eq!(guangdong.cities.len(), 21);

    let shenzhen = city(guangdong, "440300");
    assert_eq!(shenzhen.choice.label, "深圳市");
    assert_eq!(
        district_pairs(shenzhen),
        vec![
            ("440303", "罗湖区"),
            ("440304", "福田区"),
            ("440305", "南山区"),
            ("440306", "宝安区"),
            ("440307", "龙岗区"),
            ("440308", "盐田区"),
            ("440309", "龙华区"),
            ("440310", "坪山区"),
            ("440311", "光明区"),
        ]
    );

    // 同省的广州市不能混入深圳的区县。
    let guangzhou = city(guangdong, "440100");
    assert_eq!(guangzhou.choice.label, "广州市");
    assert_eq!(guangzhou.districts.len(), 11);
    assert!(
        !guangzhou
            .districts
            .iter()
            .any(|district| district.id == "440305")
    );
}

#[test]
fn stages_keep_the_old_fixed_values_and_grade_filters() {
    let options = options().unwrap();
    let stages = options
        .stages
        .iter()
        .map(|stage| (stage.choice.id.as_str(), stage.choice.label.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(stages, vec![("1", "小学"), ("2", "初中"), ("3", "高中")]);

    assert_eq!(
        stage_grades(&options.stages[0]),
        vec![
            ("1", "一年级"),
            ("2", "二年级"),
            ("3", "三年级"),
            ("4", "四年级"),
            ("5", "五年级"),
            ("6", "六年级"),
        ]
    );
    // 旧版的中学阶段即初中学段，年级为七、八、九年级。
    assert_eq!(
        stage_grades(&options.stages[1]),
        vec![("7", "七年级"), ("8", "八年级"), ("9", "九年级")]
    );
    assert_eq!(
        stage_grades(&options.stages[2]),
        vec![("10", "高一"), ("11", "高二"), ("12", "高三")]
    );
}

#[test]
fn same_city_label_resolves_by_its_parent_province() {
    // 河南、湖北、海南都有"省直辖县级行政区划"，ID 与下辖区县各不相同。
    let options = options().unwrap();
    let henan = city(province(options, "410000"), "419000");
    let hubei = city(province(options, "420000"), "429000");
    let hainan = city(province(options, "460000"), "469000");
    for branch in [henan, hubei, hainan] {
        assert_eq!(branch.choice.label, "省直辖县级行政区划");
    }
    assert_eq!(
        district_pairs(henan),
        vec![("419001", "济源市")],
        "河南分支不能混入其他省的直管县"
    );
    assert_eq!(
        district_pairs(hubei),
        vec![
            ("429004", "仙桃市"),
            ("429005", "潜江市"),
            ("429006", "天门市"),
            ("429021", "神农架林区"),
        ]
    );
    assert_eq!(hainan.districts.len(), 15);
    assert_eq!(
        (
            hainan.districts[0].id.as_str(),
            hainan.districts[0].label.as_str()
        ),
        ("469001", "五指山市")
    );
    assert_eq!(
        hainan.districts[14].id.as_str(),
        "469030",
        "海南分支不能混入其他省的直管县"
    );

    let mut seen = HashSet::new();
    for district in hainan
        .districts
        .iter()
        .chain(&hubei.districts)
        .chain(&henan.districts)
    {
        assert!(
            seen.insert(district.id.as_str()),
            "直管县跨省重复：{}",
            district.id
        );
    }
}

#[test]
fn same_district_label_keeps_its_own_parent_branch() {
    let options = options().unwrap();
    // 鼓楼区在江苏南京、江苏徐州、福建福州、河南开封各有一个，ID 不同。
    let gulous = [
        ("320000", "320100", "320106"),
        ("320000", "320300", "320302"),
        ("350000", "350100", "350102"),
        ("410000", "410200", "410204"),
    ];
    let mut ids = HashSet::new();
    for (province_id, city_id, district_id) in gulous {
        let branch = city(province(options, province_id), city_id);
        let hits = districts_named(branch, "鼓楼区");
        assert_eq!(hits.len(), 1, "{} 应只有一个鼓楼区", branch.choice.label);
        assert_eq!(hits[0].id, district_id, "{}", branch.choice.label);
        assert!(ids.insert(hits[0].id.as_str()));
    }
    assert_eq!(ids.len(), 4);

    // 北京与长春都有朝阳区，按父级城市区分。
    let beijing = city(province(options, "110000"), "110100");
    let changchun = city(province(options, "220000"), "220100");
    assert_eq!(districts_named(beijing, "朝阳区")[0].id, "110105");
    assert_eq!(districts_named(changchun, "朝阳区")[0].id, "220104");
}

#[test]
fn non_numeric_district_id_is_preserved() {
    let options = options().unwrap();
    let wuhan = city(province(options, "420000"), "420100");
    assert_eq!(wuhan.choice.label, "武汉市");
    let donghu = wuhan
        .districts
        .iter()
        .find(|district| district.label == "东湖高新区")
        .expect("缺少东湖高新区");
    assert_eq!(donghu.id, "2093227594173513728");
}

#[test]
fn city_without_districts_stays_empty() {
    // 海南儋州市在旧快照中没有区县子节点，不能凭空补数据。
    let options = options().unwrap();
    let danzhou = city(province(options, "460000"), "460400");
    assert_eq!(danzhou.choice.label, "儋州市");
    assert!(danzhou.districts.is_empty());
}

#[test]
fn paper_types_match_the_old_fixed_values() {
    let options = options().unwrap();
    let paper_types = options
        .paper_types
        .iter()
        .map(|paper_type| (paper_type.id.as_str(), paper_type.label.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        paper_types,
        vec![
            ("1", "阶段测试题"),
            ("2", "期末模拟题"),
            ("3", "单元测试题")
        ]
    );
}

#[test]
fn options_are_parsed_once_and_reused() {
    let first = options().unwrap();
    let second = options().unwrap();
    assert!(std::ptr::eq(first, second));
}
