# WordTTS Rust 开发约定

适用范围仅 `wordtts-rust/`。修改代码前先读 [架构与代码规范](docs/architecture.md)，沿现有用户入口确认真实文档、音频和录入数据的流向。

- 桌面端经 `/api/v1` 调用后端。两端各自只依赖 `wordtts-protocol` 这一个工作区 crate。
- 单个手写代码文件上限 **1500 行**。每个目录最多 **12 个直属代码文件**，测试和脚本按同一规则统计。文件集中时按业务职责建立子目录。
- 新代码按业务职责归位。跨模块接口用最小可见性，按现有实现复用。使用类型表达角色、状态和动作，处理失败和重试后再确认用户界面的完成状态。
- 首次发布前直接调整当前数据结构和接口。历史格式兼容需要明确的用户需求。

提交前从 `wordtts-rust/` 运行 `cargo fmt --all --check` 和 `cargo test --locked --workspace`。可用 `cargo test --locked -p wordtts-protocol --test architecture` 单独检查文件预算与 crate 依赖，打包脚本也会运行这项检查。
