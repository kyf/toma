# 参与 Toma 开发

先阅读[领域词典](docs/concepts/README.md)、[架构决策](docs/adr/0001-foundation.md)和[工程标准](docs/development/README.md)。从[路线图](docs/roadmap/README.md)选取有明确验收条件的独立改动。

1. 在对应 Crate 添加行为测试，跨适配器的变化附协议样本和失败用例。
2. 更新实际实现、受影响的示例和支持范围。未实现的集成保持明确标记。
3. 执行 `bash scripts/check.sh`，在提交中记录可复现的验证和仍未验证的范围。
4. 使用[变更模板](.github/PULL_REQUEST_TEMPLATE.md)说明行为、权限变化、测试证据和迁移风险。避免提交凭证、原始业务数据、编译产物或本机绝对路径。
