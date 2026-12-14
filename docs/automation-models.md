# 自动化模型训练与评测

判定模型处理角色配音性别、考区、年级、试卷分类、试卷类型和试卷模板。应用和离线工具使用同一份 Rust 渲染逻辑。`wordtts-decision-v3` 使用 Qwen3.5 的对话边界，从 `Answer:` 后读取前导空格加候选字母。试卷分类用 `I/J/V`，试卷类型用 `K/L/M/W`，两个任务分别用 `V` 和 `W` 表示待确认。其他任务沿用 `U` 待确认。换序只移动业务候选，两次都达到 60% 并指向同一业务候选才采用。课名翻译走独立的聊天模型槽位。

试卷分类优先使用已核对的题型结构，送模型时保留每套卷的题型。试卷类型优先使用录入声明和题头。明确的跨单元范围归为阶段测试，`U5-2` 这样的套号仍属于单一单元。类型证据冲突或模型弃权时，录入草稿等待人工选择。

## 安装与恢复

安装时先检查文件结构、张量边界和模型用途，再用临时文件启动本机推理。判定模型必须完成换序读出，翻译模型必须能给出中文。首次使用可能需要下载运行时。通过后才替换目标文件，在同一目录保留一份 `*.previous.gguf`。如需恢复，可在设置中重新导入该备份。自检只验证能否运行，字段质量需另行评测。

## 采集

从「设置中心 → 数据采集」导出 ZIP。包内的 `training/coverage.json` 包含文稿分组、整套任务分级和每个任务的字段样本数。`training/decisions.jsonl` 中每条记录带有候选 ID、实际模型证据、人工选择及其关联的建议事件。模型参与时记录具体 GGUF 的 SHA-256 和结果。人工选择前的未决候选也会采集。文稿尚未录入平台时，明确确认过的字段仍可用于判定训练。

字段标签来自明确的人工操作，试听或批量保存时带入的默认值不会产出标签。整卷的分类和类型即使已由文稿规则识别，手动确认时也会采集当时的模型候选与证据。角色样本用音色目录里的性别作为标签。真实的待确认样本应由审核者明确标注为 `expected: null`，删除字段或跳过候选无法作为该标签。

以下命令校验导出包，然后按文稿内容分组划分训练、验证与测试集。多份导出按从旧到新的顺序传入。同一份文稿的全部样本保留在同一分组中。用 `--reviewed` 指定经过独立复核的 JSONL，每行包含 `id`、`group`、`task`、`evidence`、`options` 和 `expected`。候选包含 `id` 和 `label`，答案使用候选 ID。跨来源补样时，把同一单元或同源套卷的各版本归到同一组，在训练前固定留出集并记录各类标签的出处。

```sh
cargo build --locked -p wordtts-server
python3 scripts/automation_model/prepare.py decision-data collection.zip --reviewed reviewed.jsonl --families families.json
python3 scripts/automation_model/prepare.py next-data collection.zip newer.zip --reviewed reviewed.jsonl --families families.json --frozen decision-data/manifest.json
```

## 训练与交付

在有 MLX 的 Apple Silicon 环境中运行。训练脚本调用后端生成所有循环换序，并校验候选分词与提示词边界。冻结基座，只训练输出层中候选答案的权重增量。训练在同一文稿的全部换序上计算候选交叉熵，并将概率按业务 ID 对齐后计算一致性损失。带原文结构的试卷分类和试卷类型在训练中获得较高权重。专项重训时可用 `--frozen-head` 附上同一基座的既有权重，保留当前训练集和验证集未使用的答案行。用完整验证集选检查点，选择指标对错填扣分，并提高试卷分类和类型的权重。测试集仅校验文件哈希，其提示词留到最终评测。输出目录含所选权重、各检查点的验证指标、基座和数据哈希以及训练环境版本。

```sh
python3 scripts/automation_model/train.py target/debug/wordtts-server decision-data "$WORDTTS_MLX_BASE" decision-run
```

用 llama.cpp b13005 的源码、转换依赖和量化工具导出。脚本把 `answer-head.safetensors` 中的增量写入独立的输出矩阵，默认使用 `Q8_0`。MLX 中的 Qwen3.5 RMSNorm 权重已包含偏移量，封装脚本会抵消 Hugging Face 转换器的重复偏移，并逐个核对最终 GGUF 中的这些权重。

```sh
python3 -m mlx_lm convert --hf-path "$WORDTTS_MLX_BASE" --mlx-path decision-base --dequantize
python3 scripts/automation_model/export_qwen35.py decision-base "$WORDTTS_LLAMA_CPP" \
  "$WORDTTS_LLAMA_CPP_BIN/llama-quantize" decision-model.gguf --contract wordtts-decision-v3 \
  --answer-head decision-run/answer-head.safetensors
```

用与应用相同版本的 `llama-server` 对最终量化文件运行离线评测。报告含模型和评测集的 SHA-256，并按任务统计正确填值、错填、漏填、正确弃权、换序一致和推理错误。逐条记录含两轮的候选概率，排列顺序为业务候选后接弃权。需要自动验收时，可传入 `--gate limits.json`，文件包含整数 `min_correct_fill` 与 `max_wrong_fill`。评测集应覆盖准备启用的字段以及确实需要弃权的样本。

```sh
target/debug/wordtts-server --automation-model evaluate \
  "$WORDTTS_LLAMA_CPP_BIN/llama-server" decision-model.gguf \
  < decision-data/test.jsonl > decision-run/gguf-evaluation.json
```

留存检查点、数据清单和最终 GGUF 的评测报告，后续即可核验训练所使用的数据和实际交付的权重。

## 固定留出集和交付比较

`--families` 是可选 JSON 文件，键为 `source_text_sha256`，值为手工核对后的同源标识。文件内容相同会自动归组，文字变化后的同套卷应明确映射到同一家族。至少提供三个互不重叠的家族，其中两个家族需要有独立复核样本。只有 `--reviewed` 指定的样本能进入验证集和测试集。复核要独立完成，直接拷贝建议或预选答案会污染评测。每个留出集保留样本 ID 与哈希。`--frozen` 复用上一版清单，新增家族只进训练集，新加入的留出家族成员隔离并计入 `excluded`。冻结标签缺失、改写或跨家族时停止准备。

训练从零增量的基座开始比较。候选不得让任何已覆盖字段的正确填值或正确弃权减少、错填增加。若基座胜出，`validation.json` 会记录 `selected` 为 `base`。最终量化文件仍需单独验收。样本编号必须非空且唯一，验收配置中未知的字段会被拒绝。比较脚本会核对逐条样本的编号、任务、候选和标签，并用两轮概率重算每个字段及整体的结果。任一字段的换序一致数下降也会阻止通过。以下阈值仅为格式示例，应按验证集结果制定，未达到样本量时继续人工确认。

```json
{
  "min_correct_fill": 30,
  "max_wrong_fill": 1,
  "tasks": {
    "voice": {"min_samples": 40, "min_correct_fill": 25, "max_wrong_fill": 0, "max_missed_fill": 5}
  }
}
```

在同一组冻结样本上分别评测候选、基座和当前交付版，保存三份报告。脚本会拒绝样本摘要不同、推理出错、任务缺失或字段退步的报告。

```sh
python3 scripts/automation_model/compare.py candidate.json base.json current.json
python3 -B -m unittest discover -s scripts/automation_model
```

## 试卷专项实验

在仓库根目录运行 `python3 -B scripts/benchmarks/document_decisions.py > documents.jsonl` 可在临时目录逐份导入样卷并读取 `/jobs/{id}/automation`。输出为纯规则产生的字段和置信度，不能直接当作人工标签。需要先构建调试版服务端。

用以下命令生成试卷对照样本。输入须为 v3 数据集，并使用本项目的试卷分类和类型选项。脚本只扩充训练集，保留验证集和测试集原始字节。新增 52 条合成样本，覆盖同题头下的单题型、多题型、缺少题型、套号、跨单元、期中和期末。仅用于试卷专项训练，不能计入独立复核样本量。

```sh
python3 -B scripts/automation_model/paper_cases.py decision-data contrast-data
```

使用上文的训练及导出命令，将数据目录改为 `contrast-data`。专项运行时使用 `--frozen-head` 保留其他任务的答案行。用同一后端和运行时依次评测原模型及候选，分别保存报告。

```sh
target/debug/wordtts-server --automation-model evaluate "$WORDTTS_LLAMA_CPP_BIN/llama-server" candidate.gguf < contrast-data/valid.jsonl > candidate-valid.json
python3 -B scripts/automation_model/calibrate.py contrast-data candidate-valid.json > calibration.json
python3 -B scripts/automation_model/compare.py candidate-valid.json current-valid.json
```

校准脚本校验验证集摘要、字段、标签、两轮输出和统计，按字段扫描 50% 到 100% 的阈值。每档都要求两轮选中同一候选。报告列出覆盖率、已填项精度、错填、漏填、应留空时的误填和换序分歧。无填值时精度为空。探索值优先减少错填，其次增加正确填值，同分保留离现有阈值更近的值。脚本不会修改应用设置。验证集缺乏待确认样本或同源组太少时，即使观察到零错填，也不能作为降低生产阈值的依据。

## 对照训练与量化后的判断

给导出命令增加 `--diagnostic-f16 candidate-f16.gguf` 可在量化输出旁保留 F16 中间文件。它没有应用导入所需的判定契约，只供离线诊断。用同一运行时对 F16 和 Q8 分别执行验证，随后在 MLX 环境运行以下命令。

```sh
target/debug/wordtts-server --automation-model evaluate "$WORDTTS_LLAMA_CPP_BIN/llama-server" candidate-f16.gguf < contrast-data/valid.jsonl > candidate-f16.json
python3 -B scripts/automation_model/parity.py target/debug/wordtts-server contrast-data \
  "$WORDTTS_MLX_BASE" decision-run parity.json candidate-f16.json candidate-valid.json
```

`decision-run` 应指向该次训练输出，基座使用训练时的原始 MLX 目录。脚本核验基座、验证集、报告摘要与两轮概率，按业务候选顺序回放已保存的答案权重。输出中的 `changed_decisions` 只统计实际填值改变，`changes` 还列出同样留空但原因改变的样本。候选序号从 0 开始，空值表示留空。使用新的输出路径以保留先前报告。评测报告的模型哈希需与导出文件核对，使用相同验证集本身不能证明权重来源相同。

## 间隔训练与连续验收

`train.py` 的可选参数 `--margin 0.8 --steps 1200` 在计算训练交叉熵时将标注答案的 logit 减去 0.8，使模型必须拉开更大差距才能达到相同损失。明确标注的待确认答案同样参与。默认间隔为 0。验证、量化和应用推理保留原始分数及 60% 门槛。超过 400 步的实验会每 400 步额外保存验证指标。训练参数写入 `provenance.json`。

先用当前交付权重准备同一契约的各组基线报告，再用以下命令连续验收量化候选。最后一组历史回放可省略或重复传入。

```sh
python3 -B scripts/automation_model/acceptance.py target/debug/wordtts-server \
  "$WORDTTS_LLAMA_CPP_BIN/llama-server" candidate.gguf contrast-data acceptance-run \
  current-valid.json current-test.json --replay history.jsonl current-history.json
```

脚本按验证集、冻结测试集、历史回放顺序执行，前一阶段失败后停止。候选文件、基线模型、契约、样本证据与标签均需与各阶段报告一致。所有字段须满足逐项比较要求，冻结测试集还须有至少一项实际改善（正确填值增加、错填减少或正确留空增加）。可传 `--validation-report candidate-valid.json` 复用同一候选的验证结果。每次使用新输出目录，检查 `summary.json` 和各阶段的逐条记录。通过仅代表所提供数据上的相对改善，不会安装模型。多次实验使用过的历史测试数据应作为回归样本，正式发布前另收集独立复核样本。

训练前的输入检查按任务、提示词可见证据和候选文字集合匹配，忽略候选顺序及内部编号。出现同一输入对应不同答案、训练与验证重复、选项无法区分时停止。来源为 `constructed_structure`、`constructed_scope`、`synthetic_contrast` 的重复训练样本只保留首次出现的一条，真实人工操作不会因同一规则被删除。原始文件和冻结集保持不变。训练记录中的 `effective_training_rows` 和 `excluded_synthetic_duplicates` 分别保存实际训练数量及重复编号对应关系。
