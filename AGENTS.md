# Toma 仓库工作约定

- 在仓库根目录运行命令。先读 README、docs/roadmap/progress.md、相关 ADR 和模块测试。保留既有变更，不改写他人历史。
- 工作区遵循 docs/architecture/README.md 的职责划分。公共业务 API 通过 toma 暴露。供应商、存储、传输及沙盒后端放在 integrations。
- 先验证最小行为，再运行 bash scripts/check.sh。提交说明覆盖真实验证结果、已知限制和可接续的任务。网络集成默认使用脱敏离线样本。
- 运行时统一检查动作。不得为通过测试而绕开租户隔离、审批、预算或沙盒。未实现功能必须显式说明。在文档中区分约定、实现、验证。
- 未决业务选择记录于 docs/roadmap/questions.md。保持当前安全行为，继续其他独立任务。未经授权不发布包、不部署服务、不写入真实业务数据。
