# 示例索引

从仓库根目录执行 `bash scripts/smoke.sh`，会运行适用于当前平台的示例与一个 CLI 样例。HTTP 回环与独立本机 Server 示例需要允许绑定本机临时端口。第一次下载依赖需要联网。各示例源码位于此目录，在所属包的 Cargo.toml 注册。

| 场景 | 命令 |
| --- | --- |
| [销售、教育和编程完整验收](business-acceptance/README.md) | `bash scripts/check-container.sh`（Linux Docker） |
| [销售和教育本地检查](business-acceptance/README.md) | `cargo run --locked -p toma-business-acceptance` |
| [按步骤查看计划、Skill 和工具执行](plan-trace/main.rs) | `python3 scripts/trace.py --demo plan` |
| [按需发现工具和并发查询订单](order-lookup/main.rs) | `cargo run --locked -p toma --example order-lookup` |
| [授权复用上一轮查询结果](session-history/main.rs) | `cargo run --locked -p toma --example session-history` |
| [最小嵌入式应用](hello-agent/main.rs) | `cargo run --locked -p toma --example hello-agent` |
| [从工具请求恢复执行](resumable-loop/README.md) | `cargo run --locked -p toma-storage-sqlite --example resumable-loop` |
| [固定流程审批后创建跟进单](write-workflow/README.md) | `cargo run --locked -p toma-storage-sqlite --example write-workflow` |
| [写入审批后继续对话](approved-loop/README.md) | `cargo run --locked -p toma-storage-sqlite --example approved-loop` |
| [有界流式预览](stream-agent/main.rs) | `cargo run --locked -p toma --example stream-agent` |
| [长期实例休眠与唤醒](sleeping-instance/README.md) | `cargo run --locked -p toma-storage-sqlite --example sleeping-instance` |
| [分批处理工单事件](event-batch/README.md) | `cargo run --locked -p toma-storage-sqlite --example event-batch` |
| [订单事件唤醒](event-worker/README.md) | `cargo run --locked -p toma-storage-sqlite --example event-worker` |
| [脱敏审计归档与到期清理](audit-archive/README.md) | `cargo run --locked -p toma-storage-sqlite --example audit-archive` |
| [模型预算与重启去重](model-budget/README.md) | `cargo run --locked -p toma-storage-sqlite --example model-budget` |
| [有界多轮会话](chatbot/main.rs) | `cargo run --locked -p toma --example chatbot` |
| [审批和重启后核对跟进单](sales-assistant/README.md) | `cargo run --locked -p toma-storage-sqlite --example sales-assistant` |
| [重开 SQLite 后按固定流程处理工单](pinned-workflow/README.md) | `cargo run --locked -p toma-storage-sqlite --example pinned-workflow` |
| [固定流程在模型与工具之间重启](resumable-workflow/README.md) | `cargo run --locked -p toma-storage-sqlite --example resumable-workflow` |
| [教师审核后再交付反馈](reviewed-workflow/README.md) | `cargo run --locked -p toma-storage-sqlite --example reviewed-workflow` |
| [固定工作流与订单分流](fixed-workflow/README.md) | `cargo run --locked -p toma --example fixed-workflow` |
| [强类型客户查询](custom-tool/main.rs) | `cargo run --locked -p toma --example custom-tool` |
| [课程记忆纠正和删除](lesson-memory/README.md) | `cargo run --locked -p toma-storage-sqlite --example lesson-memory` |
| [课程知识与引用核验](lesson-evidence/README.md) | `cargo run --locked -p toma --example lesson-evidence` |
| [按需激活技能、读取资料与执行 Wasm 脚本](progressive-skills/README.md) | `cargo run --locked -p toma-wasmtime --example progressive-skills` |
| [激活技能正文](skill-agent/main.rs) | `cargo run --locked -p toma --example skill-agent` |
| [销售、教育与编程回归评估](domain-eval/README.md) | `cargo run --locked -p toma-wasmtime --example domain-eval` |
| [gRPC 单次运行](grpc-agent/README.md) | `cargo run --locked -p toma-grpc --example grpc-agent` |
| [Node.js 调用 Rust gRPC](grpc-interop/README.md) | `node examples/grpc-interop/run.mjs`，需 Node.js 20+ |
| [用协议生成 Python gRPC 客户端](grpc-interop/README.md) | 安装示例依赖后执行 `python3 examples/grpc-interop/run.py` |
| [本机多模板与租户授权](local-server/README.md) | `python3 examples/local-server/run.py --registry` |
| [宿主管理的本机 Server](local-server/README.md) | `python3 examples/local-server/run.py` |
| [本机 HTTP/1.1 往返](http-loopback/README.md) | `cargo run --locked -p toma-server --example http-loopback` |
| [HTTP 调用追踪](http-trace/README.md) | `cargo run --locked -p toma-server --example http-trace` |
| [销售助手 HTTP 写入恢复](http-write-recovery/README.md) | `cargo run --locked -p toma-server --example http-write-recovery` |
| [共享运行时的 HTTP 请求](http-server/README.md) | `cargo run --locked -p toma-server --example http-server` |
| [双成员委派和汇总](team-delegation/README.md) | `cargo run --locked -p toma --example team-delegation` |
| [跨进程任务去重与结算](stored-team/README.md) | `cargo run --locked -p toma-storage-sqlite --example stored-team` |
| [会话移交与状态通知](session-handoff/README.md) | `cargo run --locked -p toma --example session-handoff` |
| [持久发件与重启重投](event-outbox/README.md) | `cargo run --locked -p toma-storage-sqlite --example event-outbox` |
| [Unix 子进程收发](unix-mailbox/README.md) | `cargo run --locked -p toma-local --example unix-mailbox` |
| [本地协作](multi-agent/main.rs) | `cargo run --locked -p toma --example multi-agent` |
| [订单状态的只读 HTTP 查询](http-lookup/README.md) | `cargo run --locked -p toma-http --example http-lookup` |
| [MCP 工具调用](mcp-agent/main.rs) | `cargo run --locked -p toma-mcp --example mcp-agent` |
| [MCP HTTP 授权调用](mcp-http/README.md) | `cargo run --locked -p toma-mcp --example mcp-http` |
| [MCP HTTP 独立客户端回环](mcp-http/README.md) | `python3 examples/mcp-http/run.py` |
| [编程助手的补丁交付](coding-agent/README.md) | `cargo run --locked -p toma-storage-temporary --example coding-agent` |
| [隔离执行](sandbox-agent/main.rs) | `cargo run --locked -p toma-wasmtime --example sandbox-agent` |

真实付费请求独立放在 [OpenAI 示例](../integrations/providers/openai/README.md)，不参与检查脚本。

## 计划中的领域样例

- 销售助手后续增加客户筛选、跟进建议和多步计划。
- 教育助手已验证课程片段、版本引用与记忆纠正删除，后续补充长期身份、测评工具与定时唤醒。
- [编程助手](coding-agent/README.md)已验证私有临时文件与独立审查。后续补充真实隔离环境中的构建和测试证据。
