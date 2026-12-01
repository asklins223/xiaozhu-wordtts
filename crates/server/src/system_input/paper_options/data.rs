//! 从内置快照构建 `PaperOptions`。
//!
//! `regions.json` 由旧版 v3.4.15 的 `electron/renderer/data/region-tree.json`
//! （version 2026-09-03）离线转换：31 个省级、341 个市级、3042 个区县节点
//! 全部保留，形状为 `[id, 标签, 子节点]`，ID 一律按原值以字符串保存
//! （含武汉市东湖高新区的非数字 ID）。

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use wordtts_protocol::{PaperChoice, PaperCity, PaperOptions, PaperProvince, PaperStage};

/// 旧版固定的学段（SYSTEM_INPUT_STAGES）。
const STAGES: &[(u32, &str)] = &[(1, "小学"), (2, "初中"), (3, "高中")];

/// 旧版固定的年级（SYSTEM_INPUT_GRADES），元组为（ID、标签、学段 ID）。
const GRADES: &[(u32, &str, u32)] = &[
    (1, "一年级", 1),
    (2, "二年级", 1),
    (3, "三年级", 1),
    (4, "四年级", 1),
    (5, "五年级", 1),
    (6, "六年级", 1),
    (7, "七年级", 2),
    (8, "八年级", 2),
    (9, "九年级", 2),
    (10, "高一", 3),
    (11, "高二", 3),
    (12, "高三", 3),
];

/// 旧版固定的试卷类型（SYSTEM_INPUT_PAPER_TYPES）。
const PAPER_TYPES: &[(u32, &str)] = &[(1, "阶段测试题"), (2, "期末模拟题"), (3, "单元测试题")];

const REGIONS: &str = include_str!("regions.json");
const REGION_SOURCE: &str = "electron/renderer/data/region-tree.json";
const REGION_VERSION: &str = "2026-09-03";

#[derive(Deserialize)]
struct RegionCatalog {
    source: String,
    version: String,
    provinces: Vec<ProvinceRow>,
}

type ProvinceRow = (String, String, Vec<CityRow>);
type CityRow = (String, String, Vec<DistrictRow>);
type DistrictRow = (String, String);

pub(super) fn build() -> Result<PaperOptions> {
    let catalog: RegionCatalog = serde_json::from_str(REGIONS).context("内置地区快照无法解析")?;
    ensure!(
        catalog.source == REGION_SOURCE,
        "内置地区快照来源与代码不一致"
    );
    ensure!(
        catalog.version == REGION_VERSION,
        "内置地区快照版本与代码不一致"
    );
    Ok(PaperOptions {
        region_snapshot: Some(format!("地区数据快照 {}", catalog.version)),
        provinces: catalog.provinces.into_iter().map(province).collect(),
        stages: STAGES
            .iter()
            .map(|(id, label)| PaperStage {
                choice: choice(*id, label),
                grades: GRADES
                    .iter()
                    .filter(|(_, _, stage_id)| stage_id == id)
                    .map(|(grade_id, grade_label, _)| choice(*grade_id, grade_label))
                    .collect(),
            })
            .collect(),
        paper_types: PAPER_TYPES
            .iter()
            .map(|(id, label)| choice(*id, label))
            .collect(),
    })
}

fn province((id, label, cities): ProvinceRow) -> PaperProvince {
    PaperProvince {
        choice: PaperChoice { id, label },
        cities: cities.into_iter().map(city).collect(),
    }
}

fn city((id, label, districts): CityRow) -> PaperCity {
    PaperCity {
        choice: PaperChoice { id, label },
        districts: districts.into_iter().map(district).collect(),
    }
}

fn district((id, label): DistrictRow) -> PaperChoice {
    PaperChoice { id, label }
}

fn choice(id: u32, label: &str) -> PaperChoice {
    PaperChoice {
        id: id.to_string(),
        label: label.to_owned(),
    }
}
