# gift 文档

- [README](../README.md)：安装、快速开始、命令和安全边界。
- [Gitflow 工作流](gitflow.md)：Gitflow 分支模型、gift 配置、flow 命令和手工收尾流程。
- [架构与不变量](architecture.md)：分层、控制目录、锁、状态查询和安全规则。
- [AI 集成指南](ai-integration.md)：非交互调用、推荐循环、错误处理和自动化注意事项。
- [JSON API 参考](json-api.md)：`--json` 输出契约和字段说明。
- [贡献指南](../CONTRIBUTING.md)：gift 仓库自身的 Gitflow 开发、提交和发布流程。
- [项目规则](../AGENTS.md)：开发、修改和验证 gift 时必须遵守的边界与约定。
- [变更记录](../CHANGELOG.md)。

## 文档约定

- 用户可见的命令或 JSON 字段变化，需要同步更新 README、`docs/json-api.md` 和 `CHANGELOG.md`。
- `schema_version` 只在破坏性变更时递增；新增可选字段可以保持当前版本，调用方应忽略未知字段。
- 示例默认使用 `--root` 显式指定控制目录，避免依赖当前工作目录。
