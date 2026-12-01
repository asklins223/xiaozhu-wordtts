//! 多人配音整批合成：批次计划、页面提交与安全切割。

pub(crate) mod cut;
pub(crate) mod page;
pub(crate) mod plan;
pub(crate) mod submit;

const BOUNDARY_MS: u32 = 2000;

#[cfg(test)]
mod page_tests;
