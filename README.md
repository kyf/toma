# Toma

用 Rust 将领域工具、业务规则和模型组装成可嵌入的 Agent。Toma 管理执行步骤、权限检查、会话和可观察事件，业务应用掌握用户身份、数据访问范围与最终验收标准。

**当前为 0.1.0-dev，适合本地试用与接口验证。** 暂未发布到 crates.io。长期模块已纳入同一 Cargo Workspace，已实现部分与预留模块分别列在[交付状态](docs/roadmap/README.md)中。

[上手指南](docs/guides/README.md) · [可运行示例](examples/README.md) · [七项架构决策](docs/adr/0001-foundation.md) · [领域词典](docs/concepts/README.md) · [模块与生命周期](docs/architecture/README.md) · [协议与安全](docs/protocols/README.md) · [开发标准](docs/development/README.md) · [研发检查点](docs/roadmap/progress.md)

[销售、教育和编程验收](examples/business-acceptance/README.md)提供三条可复测的业务路径，默认使用固定模型响应。具备 Linux Docker 条件时运行 `bash scripts/check-container.sh`，也可先执行 `cargo run --locked -p toma-business-acceptance` 检查销售和教育。

[运行时改进与 Codex 源码对照](docs/architecture/codex-runtime.md)介绍会话分支和摘要、按需工具发现、只读并发、计划进度、模型能力配置及实际 Token 统计。运行 `cargo run --locked -p toma --example order-lookup` 可离线验证[订单查询](examples/order-lookup/main.rs)。

[会话历史示例](docs/guides/session-history.md)演示两轮提问只查一次订单，并分别读取对话和工具执行过程。

## 第一次运行

使用带 Cargo、rustfmt、Clippy 的稳定版 Rust。首次获取依赖需要联网。首次运行的客户查询示例不使用外部模型服务、密钥或数据库。运行完整工作区检查还需要能编译内置 SQLite 的 C 工具链。

```bash
git clone https://github.com/kyf/toma.git
cd toma
cargo run --locked -p toma --example custom-tool
```

这个例子会输出 `4 steps, {"customer_id":7,"days_inactive":16}`。第一次模型决策提出工具请求，运行时检查并执行查询，再把对应结果送回模型，最后交付输出。示例模型是确定性的，查询走真实的强类型 Rust 处理函数。参见[用 #[toma::tool] 注册业务函数](examples/custom-tool/main.rs)。

也可以从 TOML 启动内置的离线 Echo 模型。

```bash
cargo run --locked -p toma-cli -- run examples/hello-agent/agent.toml "你好，Toma"
```

在上面的客户查询示例中，运行 `TOMA_LOG=debug,payload=trace cargo run --locked -q -p toma --example custom-tool` 可以在标准错误中查看提示词、工具参数和结果。密钥值用 `*` 代替。正文可能包含业务数据，日常排查可用 `TOMA_LOG=debug`。详见[调试日志指南](docs/guides/README.md#39-按日志级别查看提示词和工具参数)。

用 `python3 scripts/trace.py --demo plan` 查看中文执行时间线。加 `--payload` 可以看到脱敏后的提示词、计划文本、工具参数和结果。按模块查看 Skill、并发调用、事件调度和检查点的方法见[指南第 40 节](docs/guides/README.md#40-用时间线排查-skill工具和调度过程)。

## 嵌入 Rust 应用

```rust
use toma::{Agent, Result, Runtime, Scope};
use toma_mock::Echo;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let agent = Agent::builder("support")
        .instructions("Summarize the ticket.")
        .max_steps(8)
        .build()?;
    let runtime = Runtime::new(Echo);
    let scope = Scope::new("demo", "operator", "ticket-42")?;
    let report = runtime.run(&agent, &scope, "Ticket 42").await;
    println!("{}", report.output?);
    Ok(())
}
```

Echo 只回显输入。换成真实提供者时，宿主保管凭证。5 个联网适配器均可按实例[设置 Base URL](integrations/providers/README.md)，另有[火山方舟接入方案](docs/guides/volcengine-ark.md)。工具需要先在 Runtime 注册，再通过 Agent 的白名单选择。运行中的同名工具无法偷偷替换隔离方式。

| 入口 | 现在可以验证 | 当前限制 |
| --- | --- | --- |
| Rust SDK 与 TOML | 同一 AgentDefinition、[授权模板与父子实例](examples/multi-agent/README.md)、决策策略、多轮会话、上下文预算、[模型额度预留与用量核对](examples/model-budget/README.md)、流式预览、结构化结果校验、取消和[脱敏审计](crates/toma/tests/audit.rs)、[独立审计归档](examples/audit-archive/README.md) | 普通 Session 仅保存在内存 |
| [Server HTTP 入口](apps/toma-server/README.md) | 宿主认证、显式导出、共享实例池与执行策略、并发限制、脱敏审计、[销售助手写入恢复](examples/http-write-recovery/README.md)和[跨服务追踪](examples/http-trace/README.md) | 支持直接挂载、[回环 HTTP/1.1](examples/http-loopback/README.md)和[多模板本机 Echo 子进程](examples/local-server/README.md)，另有[gRPC 单次调用](examples/grpc-agent/README.md)、[gRPC 邮箱](integrations/communication/grpc/README.md)和[Node.js 与 Python 客户端验证](examples/grpc-interop/README.md)。TLS 终止待实现 |
| [固定工作流](examples/fixed-workflow/README.md) | 由代码指定执行顺序、布尔分支和共同校验，模型只能返回节点结果，支持[固定版本模板恢复](examples/pinned-workflow/README.md)、[写入审批](examples/write-workflow/README.md)和[交付前审批](examples/reviewed-workflow/README.md) | 每条路径至多一个模型节点，写入和人工审批需启用动作检查点 |
| [长期实例](examples/sleeping-instance/README.md) | 固定身份、[声明式模板持久化](integrations/storage/sqlite/tests/templates.rs)、SQLite 休眠、轮次间唤醒、[持久发件与离线重投](examples/event-outbox/README.md)、持久收件、事件去重与分页发现、[有界批处理](examples/event-batch/README.md)、[收件唤醒](examples/event-worker/README.md)、[本机跨进程提示与租户名额](integrations/communication/local/README.md)、授权核对后终结 | 运行中断后不自动接管 |
| [多步执行恢复](examples/resumable-loop/README.md) | 默认 ToolLoop 和[固定流程](examples/resumable-workflow/README.md)逐动作保存，重开 SQLite 后从已确认动作继续或恢复交付 | 需显式启用，已领取但结果不明的动作不重放 |
| [单次写入的检查点](docs/architecture/write-runs.md) | [销售助手](examples/sales-assistant/README.md)、强类型审批、SQLite 恢复、幂等核对 | [循环内写入](examples/approved-loop/README.md)只回传获准的状态，原始凭证由宿主持有 |
| [长期记忆](examples/lesson-memory/README.md) | 宿主审核、来源和版本、按修订号纠正、到期隐藏与删除 | 独立于会话，不自动学习或注入模型 |
| [知识检索](examples/lesson-evidence/README.md) | 先鉴权后排序，[组合知识与记忆](crates/toma/tests/evidence.rs)，按版本核对引用并交付原文 | 有界进程内词项检索，不验证生成文本的事实性 |
| [模型](integrations/providers/openai/README.md) | Mock、OpenAI Chat 与 Responses 多模态输入、流式函数、结构化输出、会话续接、宿主 JSON/SSE/WebSocket、[方舟配置](docs/guides/volcengine-ark.md)、[Ollama、Anthropic、Gemini 纯文本请求](integrations/providers/text/README.md) | 离线协议验证。后三者未接入工具调用或流式输出 |
| [只读 HTTP 工具](integrations/tools/http/README.md) | 固定 HTTPS 目标、按记录授权、响应类型检查与字段筛选 | 单个 GET 查询，使用内存响应验证 |
| [MCP](integrations/tools/mcp/README.md) 与 [Skill](examples/skill-agent/README.md) | stdio 与 HTTP（JSON、SSE）、分页刷新、旧引用撤销、输入输出校验、[嵌入式 MCP 显式导出](examples/mcp-agent/README.md)、[HTTP 授权调用](examples/mcp-http/README.md)、[技能动态激活、资料别名与沙盒脚本](examples/progressive-skills/README.md)、受审的版本化参考资料 | MCP HTTP 已有内存和本机双进程回环示例，技能不自动执行脚本 |
| [Wasmtime](integrations/sandbox/wasmtime/README.md) | 无导入的整数计算，限制 fuel 和线性内存。[Linux Docker 进程监管](integrations/sandbox/process/README.md)支持受审固定镜像与 stdio MCP | 不执行任意宿主命令，不支持远程 Docker |
| [工作区与工件](examples/coding-agent/README.md) | 临时文件、版本更新、独立审查、权限复核和取消清理 | 单进程引用。[编程验收](examples/business-acceptance/README.md)仅在 Docker 内构建限定的算术补丁 |
| [业务回归评估](examples/domain-eval/README.md) | 同集对比、销售审批、教学引用、WASM 结果及安全阻断 | 离线样本，未采集真实账单 |
| [团队委派](examples/team-delegation/README.md) | 固定版本成员、任务关联与去重、并发限制、父子取消和显式汇总 | [同机跨进程去重与结算](examples/stored-team/README.md)需显式启用，写入仍需独立审批和核对 |
| [本地通信](integrations/communication/local/README.md) | 有界邮箱、关联回复、[同机 Unix 跨进程收发](examples/unix-mailbox/README.md)、[双向确认移交和主题订阅](examples/session-handoff/README.md) | 移交和订阅限进程内，Unix 连接不自动重发 |

## 开发与验证

```bash
cargo test --locked -p toma
bash scripts/check.sh
```

完整检查会编译可选适配器，执行格式、静态分析、单元及集成测试、[示例](examples/README.md)和 CLI，并校验文档链接。HTTP 回环和本机子进程示例需要允许绑定本机临时端口。只需要 SDK 的应用无需编译 Wasmtime 或模型 HTTP 客户端。贡献前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。
