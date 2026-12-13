# 样卷导入与音色建议基线

[返回审查报告](README.md) · 2026-12-12 · macOS，现有本地 Debug 构建，隔离数据目录

## 测了什么

1. 遍历仓库 [examples/documents](../../examples/documents) 下全部 DOCX 和 XLSX。每份文件只测一次，串行执行。参考[本地集成测试](../../crates/server/tests/local_workflow.rs#L185)预置 Amanda、George 和晓燕三个音色，不安装判定模型。
2. 通过本机认证的 `/api/v1` 请求 `POST /jobs?filename=文件名`，请求体为文件字节。记录返回的文稿类型、勾选段数和核对提示。耗时包含本机 HTTP 往返、创建任务和客户端读取结果，不含下一步建议请求。没有分离版面渲染、解析与磁盘开销。
3. 对每个任务以刚获得的版本请求 `POST /jobs/{id}/workflow/review`，传入 `kind=voices` 和 `expected_version`。汇总建议行中有推荐值的行数和 `model_required`。没有合成、计费或提交试卷。

**30 份都能导入，共勾选 1,074 段。** 29 份 DOCX，1 份 XLSX。按返回类型统计有 18 份试卷、11 份课文、1 份词表。9 份出现 11 条核对提示，其中 7 条推断编号，3 条缺号，1 条题数不一致。未为所有题目、答案、切分或角色建立人工标准答案，导入成功率不能代表解析准确率。

**建议列表存在覆盖缺口。** 共 20 行可见角色建议，16 行有推荐值。6 份的模型标志为真，包含 3 份显示 2 / 2 同时返回「部分角色需要在朗读设置中确认音色」。分别是人教九上课文跟读 U1、U2 和课文跟读人教九上 U1。列表会略过没有候选的角色。这个比例只描述当前三音色目录下的接口输出，不能推断模型效果或真实音色库表现。表格的破折号表示没有提示、没有角色行或标志为假。

**耗时仅用于挑选性能样本。** 本轮导入耗时相加 115.091 秒，中位数 2.682 秒，最慢的武汉新题型 U4 为 11.865 秒。建议用 Release 构建、固定设备与缓存状态重复测量导入到可核对首题、全稿可浏览的时间，分别记录各阶段。不要把本表当发布版性能承诺。

| 原文件 | 类型 | 勾选段数 | 接口返回的核对提示 | 有推荐 / 可见行 | 模型标志 | 导入秒数 |
| --- | --- | ---: | --- | ---: | --- | ---: |
| [7上-U2-信息获取.docx](../../examples/documents/7上-U2-信息获取.docx) | 试卷 | 14 | 第 7 题题号由相邻编号推断、第 8 题题号由相邻编号推断、第 9 题题号由相邻编号推断 | — | — | 2.568 |
| [7上-U6-信息获取(1).docx](../../examples/documents/7上-U6-信息获取%281%29.docx) | 试卷 | 14 | — | — | — | 1.798 |
| [S1-听后应答.docx](../../examples/documents/S1-听后应答.docx) | 试卷 | 7 | 第 9 题题号由相邻编号推断 | — | — | 1.171 |
| [U6单词导入模板.xlsx](../../examples/documents/U6单词导入模板.xlsx) | 词表 | 80 | — | — | — | 0.028 |
| [Unit5 Play by the rules信息获取专项.docx](../../examples/documents/Unit5%20Play%20by%20the%20rules信息获取专项.docx) | 试卷 | 14 | — | — | — | 2.537 |
| [regression/课文跟读-7上-Unit6 Reading Practice.docx](../../examples/documents/regression/课文跟读-7上-Unit6%20Reading%20Practice.docx) | 课文 | 93 | — | 0 / 2 | 是 | 1.841 |
| [reported/课文跟读-7上-Unit6 A Day in the Life.docx](../../examples/documents/reported/课文跟读-7上-Unit6%20A%20Day%20in%20the%20Life.docx) | 课文 | 93 | — | 4 / 5 | 是 | 2.378 |
| [七上Starter Unit 1 Hello听后记录并转述信息专项-答案扩展(1).docx](../../examples/documents/七上Starter%20Unit%201%20Hello听后记录并转述信息专项-答案扩展%281%29.docx) | 试卷 | 1 | — | — | — | 4.053 |
| [七上Starter Unit 1 听说测试题（2026新题型）.docx](../../examples/documents/七上Starter%20Unit%201%20听说测试题（2026新题型）.docx) | 试卷 | 15 | — | — | — | 5.039 |
| [七上Starter Unit1 Hello模仿朗读专项.docx](../../examples/documents/七上Starter%20Unit1%20Hello模仿朗读专项.docx) | 试卷 | 2 | — | — | — | 1.296 |
| [七上StarterUnit2听说测试题-信息转述答案扩展版.docx](../../examples/documents/七上StarterUnit2听说测试题-信息转述答案扩展版.docx) | 试卷 | 15 | 第 14 题题号由相邻编号推断 | — | — | 5.917 |
| [九上Unit1模仿朗读(1).docx](../../examples/documents/九上Unit1模仿朗读%281%29.docx) | 试卷 | 2 | 模仿朗读原文标 1 题，识别出 2 题 | — | — | 1.220 |
| [人教九上课文跟读U1.docx](../../examples/documents/人教九上课文跟读U1.docx) | 课文 | 68 | — | 2 / 2 | 是 | 2.929 |
| [人教九上课文跟读U2.docx](../../examples/documents/人教九上课文跟读U2.docx) | 课文 | 75 | — | 2 / 2 | 是 | 2.873 |
| [佛山七上Starter 1.docx](../../examples/documents/佛山七上Starter%201.docx) | 试卷 | 20 | 这道题缺少题号 | — | — | 5.883 |
| [佛山七上U6（综合）(1).docx](../../examples/documents/佛山七上U6（综合）%281%29.docx) | 试卷 | 24 | 这道题缺少题号 | — | — | 7.948 |
| [佛山外研八上U6（综合）.docx](../../examples/documents/佛山外研八上U6（综合）.docx) | 试卷 | 24 | 这道题缺少题号 | — | — | 9.814 |
| [信息转述及询问信息 7上- U1.docx](../../examples/documents/信息转述及询问信息%207上-%20U1.docx) | 试卷 | 3 | — | — | — | 11.792 |
| [听后选择-7上 Starter Unit 1 Hello!.docx](../../examples/documents/听后选择-7上%20Starter%20Unit%201%20Hello!.docx) | 试卷 | 6 | — | — | — | 1.802 |
| [模仿朗读-7上-U5-U6.docx](../../examples/documents/模仿朗读-7上-U5-U6.docx) | 试卷 | 6 | — | — | — | 1.435 |
| [武汉新题型-U4.docx](../../examples/documents/武汉新题型-U4.docx) | 试卷 | 19 | 第 16 题题号由相邻编号推断 | — | — | 11.865 |
| [武汉新题型-U5-1.docx](../../examples/documents/武汉新题型-U5-1.docx) | 试卷 | 19 | 第 16 题题号由相邻编号推断 | — | — | 7.199 |
| [江门九上U5（套卷）信息转述题改写.docx](../../examples/documents/江门九上U5（套卷）信息转述题改写.docx) | 试卷 | 9 | — | — | — | 4.093 |
| [沪教版七上Unit3 The Seasons课文跟读.docx](../../examples/documents/沪教版七上Unit3%20The%20Seasons课文跟读.docx) | 课文 | 74 | — | — | — | 2.357 |
| [沪教版七上Unit4 The Earth课文跟读.docx](../../examples/documents/沪教版七上Unit4%20The%20Earth课文跟读.docx) | 课文 | 45 | — | — | — | 1.779 |
| [课文跟读-7上-Starter Unit 1 Hello.docx](../../examples/documents/课文跟读-7上-Starter%20Unit%201%20Hello.docx) | 课文 | 37 | — | 6 / 7 | 是 | 1.667 |
| [课文跟读-7上U2.docx](../../examples/documents/课文跟读-7上U2.docx) | 课文 | 74 | — | — | — | 2.736 |
| [课文跟读-G7-1.docx](../../examples/documents/课文跟读-G7-1.docx) | 课文 | 82 | — | — | — | 3.499 |
| [课文跟读-G7-3.docx](../../examples/documents/课文跟读-G7-3.docx) | 课文 | 71 | — | — | — | 2.628 |
| [课文跟读人教九上U1.docx](../../examples/documents/课文跟读人教九上U1.docx) | 课文 | 68 | — | 2 / 2 | 是 | 2.946 |

## 优先固化的五组样例

| 样例 | 需要人工确认的基准 | 回归断言 |
| --- | --- | --- |
| 三份佛山卷 | 三处都指向模仿朗读的第 1 个条目、原文 3–5 段，核实该题型是否允许无号 | 允许时说明保留原样，不凭空补号。平台要求必填时只拦截受影响的录入动作 |
| 九上 Unit1 模仿朗读 | 核对是两段共用一题还是两道独立题 | 核对页并排给出原文计数、识别结果、关联段和导出条数 |
| 7 上 U2 信息获取 | 确认连续推断的第 7–9 题、共享录音及答案对应关系 | 保留推断来源和原编号，核对完一处可继续下一处 |
| 两份 Unit6 长课文及三份 2 / 2 的人教课文 | 标出角色、别名、适用语言、可用音色与无法判定的角色 | 每个未解决角色都能看到，切换目录后只刷新受影响的项 |
| U6 单词导入模板 | 确认 80 个勾选段的顺序、重复词与发音槽位 | 流程只展示音频交付，不出现乐学提交和无关字段 |
