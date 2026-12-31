# 从 Codex 到 Toma 的运行时改进

2026-12-30 · 源码参照 [openai/codex @ cfbdbdcc](https://github.com/openai/codex/tree/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs)。Toma 保留[现有架构决策](../adr/0001-foundation.md)，独立实现能用于销售、教育和编程的通用机制，没有引入 Codex 二进制、源码依赖或账户配置。

## 哪些行为已接入

| Codex 中的参照 | Toma 之前的限制 | 本次实现 |
| --- | --- | --- |
| [模型元数据](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/protocol/src/openai_models.rs) | 同一协议下不同模型可能接受不同输入 | [ModelProfile](../../crates/toma-model/src/profile.rs) 由宿主按别名收紧模态、流式及单轮调用数量 |
| [逐次用量](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/protocol/src/protocol.rs) | 运行时能估算与预留，API 返回的实测值只能由宿主另行读取 | [TokenUsage](../../crates/toma-core/src/usage.rs) 覆盖模型步骤、运行汇总及数值审计 |
| [历史管理](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/context_manager/history.rs)和[历史配对](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/context_manager/normalize.rs) | 只能清空或按窗口移除历史 | [Session](../../crates/toma-runtime/src/conversation.rs) 支持同作用域分支、整轮回退、历史大小统计和续接状态失效 |
| [手动与自动压缩](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/compact.rs) | 超窗直接丢弃较早问答，过长输出可能挤掉后续输入 | [历史压缩和文本裁剪](../../crates/toma-context/src/compact.rs) 支持受信本地摘要及工具长文本保留首尾 |
| [工具搜索](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/tools/handlers/tool_search.rs) | 每次都发送全部工具定义 | [按需发现](../../crates/toma-runtime/src/discovery.rs) 在 Agent 授权范围内按名称和描述检索，本轮生效 |
| [并行调度](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/tools/parallel.rs) | 同轮多个工具也逐个等待 | [受限并发](../../crates/toma-runtime/src/reads.rs) 仅用于宿主声明可并发的独立只读查询，保留调用 ID、模型顺序和逐动作成本 |
| [计划工具](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/tools/handlers/plan.rs) | 观察者只有执行事件，缺少可给用户展示的任务清单 | [计划进度](../../crates/toma-runtime/src/plan.rs) 校验后交给作用域内的宿主回调，审计只保留计数 |
| [审批和沙盒协调](https://github.com/openai/codex/blob/cfbdbdcc4a6308425c91e70d30fca332f1bdd530/codex-rs/core/src/tools/orchestrator.rs) | 新调度路径容易绕开已有检查 | 复用 Toma 的策略、实时绑定、取消和任务预算。动作检查点创建前先拒绝不能恢复的交互能力 |

## 订单查询示例

```bash
cargo run --locked -p toma --example order-lookup
```

[示例源码](../../examples/order-lookup/main.rs)用合成模型发起查询，两个 Rust 处理器分别验证租户、主体和订单，返回付款和发货状态。三个模型调用、一次搜索、两次只读查询、一次交付共计七步。与直接提供工具相比，搜索增加一次模型往返，适合工具目录大而单次任务只用少量工具的情况。小目录继续使用原来的注册方式。

```rust
let runtime = Runtime::new(provider)
    .model_profile("default", ModelProfile::text_only()
        .with_input(InputModality::Image)
        .with_streaming()
        .with_tools(4)?)?
    .tool(payment())?
    .tool(shipping())?
    .tool_search("find", 2)?
    .parallel_reads(2, ["payment", "shipping"])?;
let agent = Agent::builder("orders")
    .tool("find").tool("payment").tool("shipping").build()?;
```

- 能力配置不会让纯文本适配器获得识图能力。未配置时保留旧行为。单轮函数数量上限与执行并发数独立。OpenAI Responses 还需显式启用 `allow_batches()`。
- 每次运行先只提供搜索工具。模型传入单个 query 字段，最多 256 个 UTF-8 字节。最多取前 16 个空白分隔的词，优先名称全等，再按名称和描述包含关系评分，同分按名称排序。搜索只读本次 Agent 的允许清单，逐个复核绑定。没有命中时只保留搜索工具。模型猜测未公开名称会被拒绝。
- 同一轮只允许一个搜索动作，返回名称列表，下次请求才提供匹配的完整参数定义。后续搜索会替换选择，旧工具的结果再次进入请求前仍要验权。检索没有全局跨租户缓存。工具本身仍须验证记录级访问权。
- 并发默认关闭。仅当整个批次都在宿主声明的安全集合内才并发。每组最多 2 至 32 个，按运行独立限流。混合批次和受实例树控制的运行保留串行行为。计划、发现不能混入批次。使用 `parallel_reads` 前须确认工具无副作用、相互独立、允许中途取消。撤回本地 future 无法撤销已发出的外部请求。
- 并发组逐个记录提案，再使用组内已计费的最高步骤号记录开始和完成。结果全部成功后按请求顺序写入历史。失败、取消或超时会丢弃本组未完成的 future，不向模型发送半组结果。工具调用 ID 保留在内部历史。
- `tool_text_limit("logs", 4096)` 只裁剪指定原生工具的字符串，按 UTF-8 字节保留首尾和明确标记。结构化结果不裁剪。不要用于凭证、JSON 文本、补丁或需逐字保真的数据。
- `plan_updates("progress", sink)` 还需通过 Agent 的 tool 列表显式启用。sink 接收 Scope、Run ID 和经结构校验的 PlanUpdate。最多 32 个非空且不重复的步骤，最多一个 in_progress。清单文字属于不受信的模型输出，宿主展示时应转义。计划不会更改工作流、审批、权限或工具执行状态。

## 会话与计量

- [历史管理](../../crates/toma-runtime/src/history.rs)用本轮长度检查点和 Drop 守卫原地追加。每轮记录模型窗口的结束位置，私有步骤移出模型数组，两个视图借用同一份工具载荷。普通会话失败详情与成功历史分开。授权复用、持久化和查看方式见[会话指南](../guides/session-history.md)。

- `Session::fork()` 沿用已认证身份和可见历史，不继承远端响应句柄。分支不能用来切换用户。用 `rewind(n)` 撤掉本地最近 n 个完整问答。它不回滚业务操作，也不删除远端数据。
- `context_stats()` 统计本地问答对和 JSON 字节。手动 `compact(keep, max_bytes, summarize)` 至少将两个旧问答合成一个带标记的历史问答，保留最近 keep 对。只给受信函数传入旧历史，拒绝空白、超限或没有缩短历史的摘要。摘要不会追加到系统指令中。回退或压缩成功后重新建立模型上下文。
- `with_auto_compaction(threshold_bytes, keep, max_bytes, summarize)` 在交付成功后、淘汰旧轮次前按本地字节或对数触发。摘要失败时按原窗口淘汰。回调应为快速、无副作用的本地函数。它不自动访问模型，不能替代请求前的 Token 预算检查，也不能挽救已经超限的当前输入。会话维护 API 只作用于内存 Session。
- [Chat 和 Responses 解析](../../integrations/providers/openai/src/usage.rs)在有效终态后报告用量。Chat 流需要时启用 `include_stream_usage()`。通过 `report.token_usage()?` 汇总有完整计数的模型调用。缺少任何一轮用量则为 None，缺少细分项保留未知。缓存命中和推理量已分别计入输入和输出，不重复相加。
- 事件新增 TokensReported、PlanUpdated，外部穷举匹配需要补充分支。审计不包含计划原文、输出、密钥或外部 ID。中断或拒绝的请求仍可能产生费用，运行统计不能替代经宿主核验的 [ModelUsage 结算](../../examples/model-budget/README.md)。

## 保留的系统边界

复用 Toma 已有的 MCP、Skill、模板授权、检查点、固定流程和写入审批。未把编程终端、账号登录、宿主 Shell、代码补丁执行、插件安装和自动权限升级放入通用 Runtime。没有增加任意脚本回调。受信宿主继续管理沙盒与业务数据访问。

验证入口包括 [SDK 调度与撤权](../../crates/toma/tests/controls.rs)、[OpenAI 回环服务](../../integrations/providers/openai/tests/base_url.rs)、[持久化前置检查](../../integrations/storage/sqlite/tests/checkpoint_bindings.rs)和 [CI 示例](../../scripts/smoke.sh)。离线测试验证行为和边界，真实模型的耗时、成功率与费用需按接入点另行测量。
