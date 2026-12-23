# 研发检查点

## 2026-12-23 · Embedded 初始增量

- [架构决策](../adr/0001-foundation.md)及[运行契约](../architecture/README.md)已经建立。首个可运行版本覆盖 21 个核心 Crate、4 个适配器及 CLI，共 26 个 Workspace 成员。
- [首批实现](https://github.com/kyf/toma/commit/a8e71e87bce12927cc4e6881e8d5531fd14fca5d)在 Linux x86_64、Rust 1.100.1 验证。25 项测试通过，分别为 SDK 与运行时 13、本地通信 2、MCP 3、模型协议 3、Wasmtime 4。七个离线示例和 CLI 验证通过。
- 验证边界包括模拟模型、模拟 MCP 对端、真实本地 Wasmtime、进程内邮箱。尚未用付费模型或外部 MCP 服务验证。没有对外发布或部署。
- 复核入口为 `bash scripts/check.sh`，需要 Bash、Python 3 和稳定版 Rust。优先核对最新提交及 CI 结果。检查点记录已验证行为，后续版本以实际提交和测试结果为准。

## 2026-12-23 · 结构化交付

- Builder 与 TOML 共用命名的结果契约。模型输出经类型解析和业务规则双重校验，失败结果不进入会话。工具调用能力在模型请求前检查。
- 本地执行 bash scripts/check.sh 通过。共 28 项测试，其中 SDK 与运行时 16 项，另有七个离线示例、CLI、格式、Clippy 与文档链接检查。GitHub Actions 工作流已配置，远端状态以 Actions 记录为准。

## 下一个可独立验收的增量

1. 推进 M1 的模型流式事件、上下文裁剪与工具宏。增加中断、背压和终态测试，确保未校验的中间片段不成为最终业务结果。
2. 为 MCP 增加兼容样本、客户端 Schema 校验和受控 stdio 接入。使用本地假服务验证传输、异常断开和清理。技能目录需要路径边界和按需加载测试。
3. 设计 Task 和可持久化 RunState，增加内存与 SQLite 的同一组契约测试。审批暂挂、恢复和重复写入核对优先于高级编排。

其余范围见[路线图](README.md)。无法决定的外部选项在[未决清单](questions.md)保留。
