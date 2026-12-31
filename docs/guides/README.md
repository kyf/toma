# 从业务需求到可运行的 Agent

## 1. 选择接入方式

Rust 应用直接引入仓库内的 `crates/toma`。以下路径假设应用目录和仓库位于同一父目录。

```toml
[dependencies]
toma = { path = "../toma/crates/toma" }
toma-mock = { path = "../toma/integrations/providers/mock" }
tokio = { version = "1", features = ["rt", "macros"] }
```

复制[最小示例](../../examples/hello-agent/main.rs)即可运行。接入自定义工具时再加入 `serde` 的 derive 特性、`schemars` 和 `serde_json`。可以从[完整业务示例](../../examples/custom-tool/main.rs)开始。

## 2. 约束业务边界

1. 在宿主认证后创建 Scope，绑定租户、用户和会话。同一 Runtime 下的独立 run 默认不共享历史。需要连续对话时显式创建 [Session](../../examples/chatbot/main.rs)，通过可变借用串行推进，窗口按成功的完整交互裁剪。查看[会话历史和工具复用](session-history.md)。
2. 为业务工具定义输入和输出。输入用强类型及 `deny_unknown_fields`，业务校验在服务内部完成。凭证和主体由宿主注入，模型参数只包含业务数据。
3. 用 `Runtime::tool` 注册可信工具，或用 `Runtime::sandbox` 注册受限执行器。Agent 的 `tool` 和 `isolated_tool` 分开授权。可追加多个 `policy`，全部同意才会执行。默认没有自定义策略时仍检查显式白名单。原生插件、策略和回调必须可信。
4. 业务应用根据 `report.output` 和领域验收条件判定成功。Run ID 为进程内标识。通过 `observe` 即时接收步骤事件，重型日志处理应移出同步回调。
5. 通过 `run_with` 和可克隆的 Cancellation 中断异步任务。截止时间和取消无法强制抢占阻塞的原生代码，也不会自动回滚外部写入。对实际写操作先设计审批、幂等键和结果核对。

## 3. 配置和命令行

```toml
[agent]
name = "sales"
model = "default"
instructions = "Return evidence from customer records."
tools = ["customer"]
isolated_tools = ["double"]
skills = ["summary"]
max_steps = 12
timeout_ms = 30000
```

以上为宿主已注册相关对象时的 SDK 配置示例。CLI 当前只注册 Echo，直接运行请使用[最小 TOML](../../examples/hello-agent/agent.toml)。未知字段、空名、重复能力和不合理预算会报错。配置不能创建未授权工具、打开网络或安装软件。模型别名默认 default，最大步数默认 20，上限 10000。超时默认 30000 毫秒，上限一天。插件、凭证及 Skill 来源由受信宿主决定。

## 4. 替换模型与策略

- 实现 ModelProvider，读取指令、可见工具和历史，返回 Reply。每次模型请求只支持一个工具调用或一个完整结果。工具 ID 必须非空且本次运行未用过。Runtime 将同一 ID 绑定到执行结果。
- 实现 Strategy 可以省略模型调用或控制必经顺序。自定义策略收到只读历史，提出 Action，不能通过 Runtime 绕过权限。可参考[固定计算流程](../../examples/sandbox-agent/main.rs)。
- 真正调用模型前请阅读 [OpenAI 适配器](../../integrations/providers/openai/README.md)。不要将包含凭证的输入、完整对话和未脱敏响应写入日志。

## 5. 常见故障

| 现象 | 检查顺序 |
| --- | --- |
| Unknown | 模型别名、Skill 名、注册工具名及命名空间是否对应 |
| Denied | 作用域、显式白名单、隔离要求、策略以及业务授权 |
| InvalidInput | 属性类型、缺失字段、额外属性和业务参数 |
| StepLimit | 一次完整的模型、工具、模型、完成路径需要四步 |
| Protocol | 调用 ID、协议版本、结果类型、未支持的多调用或不完整回复 |
| Sandbox | 导入、导出签名、线性内存、fuel 和参数 |
| Timeout 或 Cancelled | 先核对外部系统是否已经执行，再决定是否重新尝试 |

## 6. 将业务函数注册成工具

SDK 重导出 `#[toma::tool]`。给异步函数添加说明即可生成无参构造函数。函数接收宿主 Scope 与明确的输入类型，返回 Result。工具名默认等于函数名，可用 name 显式覆盖。

```rust
#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Query { customer_id: u64 }

#[toma::tool(description = "查询演示客户")]
async fn customer(scope: &Scope, query: Query) -> Result<u64> {
    if scope.tenant != "demo" || scope.subject != "sales-1" || query.customer_id != 7 {
        return Err(toma::Error::Denied);
    }
    Ok(query.customer_id)
}
```

在宿主中调用 `runtime.tool(customer())?` 注册，再用 `Agent::builder("sales").tool("customer").build()?` 选择。参见[可编译示例](../../examples/custom-tool/main.rs)。第一版宏用于非泛型自由函数，依赖按 toma 名称导入。需要持有数据库连接等状态时直接实现 Tool trait。宏不更改工具的信任级别。

## 7. 校验模型交付的结构化结果

宿主注册强类型契约与业务判定器，配置通过名称引用。下面要求工单属于当前用户，且编号为正。

```rust
#[derive(serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Ticket {
    owner: String,
    number: u32,
}

let runtime = Runtime::new(Echo)
    .output("ticket", |scope: &Scope, t: &Ticket| {
        scope.subject == t.owner && t.number > 0
    })?;
let agent = Agent::builder("tickets").output("ticket").build()?;
```

TOML 在 [agent] 下设置 `output = "ticket"`。Runtime 将 Schema 提示加入请求，先解析返回的 JSON 值或 JSON 文本，再用 Serde 反序列化为 T 并执行业务断言。提示本身不保证格式。校验失败返回 InvalidOutput，不交付成果、不写入会话历史。拒绝额外属性需在业务类型上声明 deny_unknown_fields。跨系统的真实写入仍需要外部凭证核对。

自定义 ModelProvider 默认声明仅支持文本。需要工具时，提供者应显式实现 capabilities 并声明 tool_calling。Runtime 在携带工具发出模型请求前检查该声明，不匹配时返回 UnsupportedModel。宿主仍需选择具有对应能力的实际模型。

## 8. 限定模型请求的上下文大小

Builder 的 `max_context_bytes(16384)` 和 TOML 的 `[agent]` 字段 `max_context_bytes = 16384` 等价。未配置时沿用原有的会话问答对数限制。配置为零会在创建定义时失败。

每次调用模型前，框架对紧凑 JSON 元组 `[instructions, tools, turns]` 计算 UTF-8 字节数，含指令、已激活的技能、结果契约、工具 Schema 和消息转义开销。先完整保留本轮用户输入及每组工具请求和结果，再从新到旧加入历史问答及获准回放的成组工具步骤。遇到装不下的一轮就停止。裁剪只影响本次模型视图，不删除 Session 中的问答。ContextTrimmed 元数据给出丢弃对数和最终字节数。

本轮自身超过预算时返回 ContextLimit，停止下一次模型请求，不会截断工具结果。已经执行的动作仍有效。此上限控制内部请求表示的大小，不能当作供应商的 Token 数、实际 HTTP 载荷或进程内存上限。

### 为每个模型预留输出空间

宿主用 `Runtime::token_counter("default", 8192, 1024, estimate)` 给已注册的模型别名绑定计数函数。该别名的所有模型请求默认最多使用 7168 个输入 Token。宿主提供的 `estimate` 接收完整的 `ModelRequest`，返回 `Result<usize>`，需包含角色、指令、工具 Schema、历史和模型消息格式开销。它是一个受信任的本地同步回调，应快速、确定且不记录原文。前插完整问答不能导致估算值减少。参见[离线计数示例](../../examples/chatbot/main.rs)。

Agent 可用 `token_budget(4096, 512)` 或以下 TOML 进一步限制。窗口取较小值，输出预留取较大值。结合上述宿主设置，实际可使用 3072 个输入 Token。两项均为正整数且预留必须小于窗口。计数器缺失时，声明了预算的 Agent 调用该模型会返回 UnsupportedModel。

```toml
[agent]
name = "chat"
max_context_bytes = 32768

[agent.token_budget]
window = 4096
reserve_output = 512
```

两个上限同时生效。每次请求先应用字节限制，再按完整问答二分选取满足 Token 预算的最长连续后缀。模型调用前的 TokensEstimated 事件只含输入估值、有效窗口与输出预留。计数失败、本轮过大或预留耗尽窗口时停止发送。当提供者通过 max_output_tokens 报告已配置的输出上限时，最终预留还要与此值取较大值。预留只缩减输入额度，实际输出上限由模型适配器另行约束。估值不用于结算，框架未内置供应商分词器。

## 9. 给界面提供流式预览

从仓库根目录执行 `cargo run --locked -p toma --example stream-agent`。参见[完整代码](../../examples/stream-agent/main.rs)。宿主创建专用的 Tokio 有界 mpsc 通道，使用 `Runtime::run_stream` 或 `Session::send_stream`，同时消费接收端直到通道关闭。

- `Preview` 包含 Run ID、模型调用所在的步骤、从零开始的片段序号、字节数和可选文本。预览未经最终验收，不能触发业务写入。启用任何自定义 Policy 或输出契约时仅发送元数据。工具参数从不经此通道发送。预览不会写入审计事件。
- 队列满时异步等待，依然受取消信号和总截止时间约束。消费者主动关闭通道会取消运行。通道关闭既可能是成功，也可能是中断，必须检查 `RunReport.output`。只有成功结果才能进入 Session。不要先等待运行结束再消费通道，也不要保留无用的发送端副本。
- 实现模型提供者时同时重写 `ModelProvider::stream_support` 和 `ModelProvider::stream`。旧适配器升级时需补充能力声明。默认 Unsupported 拒绝流式请求，Text 仅接受无工具的文本流，TextAndTools 允许流式工具调用且仍须声明 tool_calling。能力不匹配时在估算与发出请求前返回 UnsupportedModel。实现 stream 时逐片等待 `DeltaSink::push` 并向上传递错误。每次模型调用累计文本最多 4 MiB。确认完整终止后返回 `StreamEnd::Text` 或一份完整的 `StreamEnd::Tool`。禁止同一步混合文本和工具，禁止仅因连接结束就判定成功。不支持流式的提供者默认返回 UnsupportedModel，不会再次发出非流式请求。
- 通过 `Runtime::observe` 获取运行元数据，最终以唯一 Ended 事件和 RunReport 为准。普通 `run` 和 `send` 继续使用完整回复接口。

## 10. 发现和加载磁盘技能

本节展示预加载。由模型按需搜索和激活、由调用方显式指定、读取资料与执行沙盒脚本见第 38 节。

宿主指定一份受信任、版本固定、运行期间只读的技能目录。不要使用模型传入的根目录。启动时运行以下同步操作，异步服务中将磁盘访问放入阻塞工作线程。

```rust
let catalog = toma::SkillCatalog::discover("examples/skill-agent")?;
for (name, description) in catalog.descriptions() {
    println!("{name}  {description}");
}
let runtime = Runtime::new(Echo).skill(catalog.load("summary")?)?;
let agent = Agent::builder("support").skill("summary").build()?;
```

发现阶段只解析一级子目录内 SKILL.md 的头部，要求目录名与技能名一致。最多扫描 4096 个入口，接受 256 个技能，头部最多 16 KiB。显式 load 时校验名称和描述是否发生变化并加载正文。不会自动信任新目录或授权工具，宿主仍须确保正文版本与来源可信。受信目录不应含指向敏感文件的硬链接、挂载或允许第三方并发写入的路径。

宿主可以使用 `read_resource("summary", "references/rules.md")` 单独读取已存在的 references 或 assets 文件。按技能目录句柄访问，拒绝绝对路径、非普通文件、符号链接、越界段和 scripts。单文件上限 1 MiB。读取结果不会自动送入模型，必须由宿主选择。受审核的文本接入见第 36 节。参见[技能示例](../../examples/skill-agent/main.rs)和[目录测试](../../crates/toma-skill/tests/catalog.rs)。

## 11. 给业务写入增加审批与恢复

参见[销售助手](../../examples/sales-assistant/README.md)。宿主实现 WriteTool 并显式提供 RunStore。普通模型调用、原生工具、隔离工具和待审批写入分开注册。以下 TOML 与 `Agent::builder("sales").write_tool("follow_up").build()?` 等价。

```toml
[agent]
name = "sales"
write_tools = ["follow_up"]
```

1. 从宿主已认证的 Scope 构造 RunKey，固定实例、任务和运行 ID。调用 `runtime.write_run(&agent, "v1", &store, &orders)?`。版本号由宿主绑定到不可变定义。write_tools 中的名称不会进入模型工具列表。不要把相同业务写入再包装成普通工具。
2. 使用 submit 提交稳定操作 ID、强类型输入和 Unix 毫秒过期时间。输入需能作为 JSON 对象无损往返。保存 WaitingApproval 后可退出。审批页面展示该版本的具体目标、参数、时限和身份。服务端保存展示过的 RunKey 与修订号，不能用用户上传的任意状态替换。
3. 调用 decide 时传入原检查点、已认证审批人、明确的 Approve 或 Reject，以及宿主实现的审批权限判定。跨租户、版本变化、请求变化、重复审批会被拒绝。过期时检查返回阶段，不能只检查 Result 是否为 Ok。更新参数必须走新申请。withdraw 在独占写入前可撤销原申请，宿主核验申请人身份后调用。
4. 调用 resume 并核对 RunPhase。只有 Completed 且带业务凭证才可交付。运行时重新检查 Agent 白名单、版本、策略和 WriteTool::authorize，并在写入前先持久化 Reconciling。遇到 Conflict 先重读。超时、取消、丢失回执或进程退出后，使用相同 RunKey 再次恢复。已预留的操作只调用只读 lookup，不会再次调用 write。
5. 后端必须基于 WriteContext 的主体重新鉴权，并按 operation_id 去重。相同操作和参数返回相同业务凭证，不同参数返回冲突。确认凭证需是非空、最长 256 字节且不带控制字符的引用。查不到凭证时返回 None 并交由业务核对，禁止自动重发。不要在日志里打印完整操作键、输入、审批人或凭证。

此接口用于宿主显式执行的单次写入，不会自动拦截已有的原生或 MCP 写操作。每次 resume 受 Agent 的 timeout_ms 和传入的 Cancellation 约束。取消等待不会撤销已批准的操作。提交和审批由宿主管理请求截止时间。状态库和策略回调都属于受信边界。参见[恢复约束](../architecture/write-runs.md)。

## 12. 从固定版本模板创建实例

参见[可运行的父子实例](../../examples/multi-agent/main.rs)与[实例契约测试](../../crates/toma/tests/instances.rs)。Agent 可来自 Builder 或 TOML。宿主构造 AgentTemplate，显式提供版本和授权回调。根实例的父模板参数为 None，子实例的父模板参数包含名称和固定版本。相同名称和版本不能重复注册。调用方不能替换模板内的工具、模型、策略或版本。

- InstancePool 绑定一个 Runtime。按已认证 Scope 和确切版本调用 spawn。实例 ID 仅在本池存活期间唯一，持久化操作应另用宿主提供的 RunKey。每个池按租户计算同时存活的句柄数。多池或多进程可另加共享限制，见第 32 节。
- run_once 消耗句柄，完成或放弃后释放名额。重复调用 send 或 send_stream 保留独立的有界会话。取消或到期后拒绝执行，宿主仍须释放句柄才会归还名额。这类句柄没有后台常驻线程或自动落盘行为。需要跨进程恢复会话时使用下一节的持久实例入口。
- child 需要父模板明确允许该名称和版本，还要通过子模板授权。子实例继承同一 Scope 和模型，不能增加工具或技能，不能放松已有输出契约、步骤、超时、字节或 Token 限制。即使版本不同也拒绝同名祖先。子实例借用父句柄，不能活得比父实例更久。兄弟可并发处理，父子不共享对话。
- 根深度为 0，最大深度可配至 32。整棵实例树共享根创建时的绝对截止时间、取消信号和原子步骤计数。每次策略决策前重检祖先与当前模板授权，再扣一步。已开始的决策即使失败也消耗预算。发送新消息或创建子实例不会重置总量。一次 send 仍受 Agent 自身单轮限制。
- 池仅管理通过实例句柄发起的运行，独立 Runtime 和 WriteRun 不自动加入实例树。授权回调必须快速、同步且可信。业务服务仍需在写入前核对身份与权限。

## 13. 长期实例在两轮之间休眠

[完整示例](../../examples/sleeping-instance/main.rs)首轮保存声明式模板，重开 SQLite 后按固定版本恢复，重新核对并注册。运行 `cargo run --locked -p toma-storage-sqlite --example sleeping-instance` 即可验证历史和步数没有重置。内存与 SQLite 共用 [InstanceStore 验收](../../integrations/storage/sqlite/tests/instances.rs)。

1. 从认证后的 Scope 和宿主分配的稳定 ID 创建 InstanceKey。租户、用户、会话、实例 ID 全部参与定位。调用 `pool.create_sleeping(&store, &key, "support", "v1").await?`。首次修订号为 1，重复创建返回 Conflict。存储固定模板名与版本，模板代码和授权回调仍由宿主在启动时注册。
2. 每个新输入绑定当时的休眠修订号。调用 `pool.wake(&store, &key, revision, input, &cancel).await?`。框架检查授权、模板版本、到期时间和剩余预算，通过版本比较取得唯一处理资格，转为 Processing，之后才执行模型或工具。竞争失败时不要替换成最新修订号再次投递同一事件。
3. 运行结束后，写回剩余步骤和完整的成功问答，重新进入 Sleeping。每次唤醒和休眠各增加一个修订号。先核对外层存储结果，再检查 WakeReport.report.output。用 WakeReport.state.revision() 处理下一个新输入。失败轮次只消耗已开始的步骤。超大或无法无损保存的结果不交付，前一轮历史保留，宿主应重新读取状态。
4. 休眠时不占用执行名额。实例只在当前池中受并发限额约束。重启后的历史上限与步骤额度只能收紧，原绝对到期时间不会后移。宿主需维护可信系统时间。使用 `close_sleeping` 终结该身份，在当前快照中清空会话。关闭不会清除数据库旧页或备份。

创建、入队、领取、重新休眠和关闭都要核对存储返回的实例快照。返回内容和预期不符时，Runtime 返回 `Error::Storage`，不会交付不确定的结果。提交后模板权限被撤销时，返回 `Error::Denied` 并隐藏快照及答复。两种错误都可能发生在提交成功之后。受权宿主应重读原 InstanceKey 和事件 ID，再决定如何处理。参见[回执与恢复测试](../../integrations/storage/sqlite/tests/instances/ack.rs)。

**中断处理。** 正常取消时发送 Cancellation 并等待 wake 返回。直接丢弃 Future、运行中进程退出或落盘状态不明时，重读 InstanceStore。Processing 表示仍需核对，当前不自动接管或重放。RunEvent::Ended 只说明一次运行结束，不能作为休眠已落盘的凭证。此接口由宿主主动调用，尚无后台定时器、多步恢复和自动迁移。真实业务写入仍需通过专用审批和核对机制。

## 14. 收到外部事件后再唤醒

例如宿主收到工单更新，需要先确认收件，稍后再执行模型。使用[持久收件示例](../../examples/sleeping-instance/main.rs)中的两个独立步骤。接入方先认证事件来源和目标 Scope，用宿主管理的稳定事件 ID 标识一次业务通知。同一实例内不同来源需要分配互不冲突的 ID。不要以正文、凭证或模型输出作为 ID。

1. 调用 `pool.enqueue_event(&store, &key, revision, id, input).await?`。以当前 Sleeping 修订号写入正文与 ID，返回 Queued 后才能向上游确认收件。入队不运行模型。每个实例同时只保留一条待处理事件。占用时新 ID 返回 Full，相同 ID 重送或替换正文返回 Conflict。
2. 宿主显式调用 `pool.deliver_event(&store, &key, queued.revision(), id, &cancel).await?`。只使用落盘正文，再次校验权限、模板版本、到期时间、名额和步骤。按修订号独占后才运行。普通 wake 无法绕开排队事件。未取得处理资格时取消，仍保留 Queued。使用 close_sleeping 关闭已排队的实例会撤回该事件并清空当前问答。
3. 重启、写回超时或遇到 Conflict 时，按同一个 InstanceKey 读取 `store.load_instance(&key).await?`，再调用 `state.delivery_status(id)`。不要换新 ID 重试。底层 InstanceStore、pending_event 和原始快照只向受信宿主开放，不能直接作为面向客户端的查询接口。

| 查到的状态 | 宿主处理 |
| --- | --- |
| None | 本实例没有该 ID 的记录。先核对目标与原修订号，避免把过期输入套到新一轮 |
| Queued | 已收件，可按当前排队修订号竞争投递。执行者仍需检查返回值 |
| Processing | 已有人取得资格，可能在执行或中断。禁止重放、抢占和直接关闭 |
| Completed | 成功问答已提交。事件回执不保存响应副本，后续对话可能裁剪历史 |
| Failed | 未交付成功问答，包括模型失败或输出无法保存。已经消耗的步骤不会退回 |
| Withdrawn | 关闭实例时撤回，尚未执行 |
| Interrupted | 取得执行资格后中断，经授权核对并终结。业务结果应查宿主的核对记录 |

每个事件增加一次入队修订，独占与休眠各再增加一次。ID 为非空白、无控制字符且最长 256 字节的字符串，正文上限 64 KiB。每个实例终身最多保留 1024 个事件 ID，包含待处理项。用满后拒收新 ID，旧记录不会因历史裁剪而失效。完整快照仍受 1 MiB 及状态转换预留空间约束。记录只用于判断本轮是否交付，不能证明外部写入成功或失败。业务写入仍应单独审批和核对。需要离线转交时，宿主可使用[同库发件箱](../../examples/event-outbox/README.md)保存事件，并在重开数据库后主动扫描与投递。后台消费由宿主显式启动，不自动重放中断的动作。

## 15. 核对后终结中断的实例

Processing 只证明工作者取得过执行资格。等待超时、租户名额释放或实例过期都无法证明它已经停止。若还有工作者可能写入业务系统，或外部结果尚未核清，应保留原状态。

1. 宿主停止并隔离原工作者，确保它不能继续执行。结合业务系统中的操作 ID、订单或凭证核对可能的副作用，保存核对材料，生成不含正文和凭证的证据引用。
2. 让同租户的获授权人员核对从 InstanceStore 取出的完整快照。保留原快照与已认证的审核人 Scope。调用 `pool.close_interrupted(&store, &key, &reviewed, &reviewer, evidence, confirm).await?`。confirm 接收审核人、目标实例键、当前快照和证据引用。仅在宿主确认审核权限、执行者已停止、外部操作已核清且证据与该修订号匹配时返回 true。不得直接使用客户端传入的布尔值。框架无法代替业务系统确认这些事实。
3. 运行时检查实例作用域、固定版本、当前模板授权、审核人租户及完整快照。核对引用最多 256 字节。核对通过后按修订号原子关闭，清空当前问答、待处理正文和剩余步骤。存在待处理事件时，状态变为 Interrupted。只记录已核对的事实，不生成模型回复或业务凭证。已过期实例同样允许授权终结。
4. 遇到 Conflict 时重读状态。已提交的正常问答不会被旧的核对覆盖，已关闭的实例也不允许迟到的休眠写回。通过 `state.interruption_review()` 可以核验审核人、时间、证据引用、原修订号与可选的事件 ID。仅向有权限的宿主展示。应由宿主单独保管原始核对记录。

[核对测试](../../integrations/storage/sqlite/tests/instances/review.rs)覆盖越权、错误快照、并发提交、正常写回、过期和损坏记录。[模型中断测试](../../integrations/storage/sqlite/tests/instances/inbox.rs)演示重开后的核对。此操作永久终结该身份，不接管执行、不撤销业务操作、不重新投递。

## 16. 重启后找回待处理事件

收件和发件分开扫描。`queued_events` 查已排队的输入，`staged_events` 查尚未入队的待发项。两者的游标应由宿主分别保管。发件查询先从实例快照确定模板版本，获得授权后才读取发件箱。撤权后分页跳过该实例，按实例查询会返回 Denied。存储接口仍只供受信宿主使用。

如果宿主只保留了已认证的 Scope，可以使用 [queued_events 示例](../../examples/sleeping-instance/main.rs)找回候选事件。内存和 SQLite 实现可选的 InstanceIndex。普通 InstanceStore 仍可凭已知实例键运行。

1. 调用 `pool.queued_events(&store, &scope, None, 8).await?`。一次限定一个租户、用户和会话。每页检查 1 至 64 个实例，按规范化键排序。只返回尚未过期、模板仍注册且获授权的 Queued 实例。每项只含实例键、事件 ID 和修订号。查询不调用模型，不预留名额，也不会扣减步骤。
2. 继续请求时传入 `page.next.as_ref()`。即使当前页没有事件，也要检查 next。过滤掉的休眠、处理中、已关闭、已过期或无权访问的实例也计入扫描限额。游标仅供受信宿主在当前进程内使用，切换作用域时会被拒绝。不可将存储层键、游标或分页信息直接暴露给客户端。
3. 使用每项原有的 key、revision、event_id 调用 deliver_event。投递时仍需检查完整权限和执行限制。两个工作者可以发现同一条事件，只有获得原修订号的处理资格后才能执行。若收到 Conflict，重新核对状态。发现后撤权也会阻止执行。
4. 页面之间没有全局快照。排在游标之前的新事件需从头扫描才能发现。宿主控制扫描次数、取消和时间限制。遇到存储错误时先核对后端，不跳过损坏记录。本接口没有启动常驻消费者或定时任务。

可运行 `cargo test --locked -p toma-storage-sqlite --test instances discovery` 复现[作用域、分页与重启测试](../../integrations/storage/sqlite/tests/instances/discovery.rs)。

## 17. 让宿主一次处理一页事件

待发事件先入队，已入队的事件再执行。使用[发件示例](../../examples/event-outbox/README.md)中的 `pool.flush_batch(&store, &scope, cursor.as_ref(), 16, &cancel).await?`，最多检查 16 个实例，逐个转交最早的待发事件。返回的 `FlushReport` 包含本页可交付的各项结果、隐藏明细的数量、取消标志和下一页游标。查看每项 `result`，不能仅凭整页返回成功就确认所有收件。已入队意味着消息进入收件槽，尚未调用模型。

如果业务只需要知道每项处理的结果，可用 `pool.dispatch_batch(&store, &scope, cursor.as_ref(), 16, 4, &cancel).await?`。这个调用最多检查 16 个实例，同时处理至多 4 个事件。扫描量和并发上限分别允许 1 至 64，实际并发还受当前实例池的租户名额限制。框架不会自行创建后台消费者。参见[工单示例](../../examples/event-batch/main.rs)。

- 返回的 BatchReport.items 按完成顺序排列。使用每项的 event 关联原实例、事件 ID 和排队修订号。只在受信宿主内处理这些标识。每项各自重新鉴权和取得执行资格。一个事件投递失败不会取消同批其他事件。
- 先检查整个调用的 Result，再检查每项的 result。若该项返回错误，使用原事件 ID 读取持久状态。Full 可能表示池名额已占满，Conflict 可能表示其他工作者已处理。不要直接更换修订号重投。
- 每项 result 成功时，BatchDelivery.revision 指向提交后的修订号。还需检查 run_result，模型失败或执行中取消也能成功保存失败回执。报告不收集输出和对话历史。需要实时取得具体回答时使用上一节的逐条投递接口。
- 未取消时继续使用 next，空页也可能有后续。发出取消信号后等待 dispatch_batch 结束。发现阶段取消会返回 Cancelled，投递阶段取消会停止领取新任务，等待已开始的处理结束，并返回 cancelled 为 true、next 为空的报告。后续使用新的令牌从头扫描尚未领取的事件。直接丢弃 Future 可能留下 Processing。

运行 `cargo test --locked -p toma-storage-sqlite --test instances batch` 可复现[并发、取消、失败与抢占测试](../../integrations/storage/sqlite/tests/instances/batch.rs)。

## 18. 收件提交后唤醒消费者

[订单示例](../../examples/event-worker/main.rs)展示本地消费者如何先恢复已入队事件，再等待新订单更新。宿主用认证后的 Scope 调用 `let (inbox, mut worker) = pool.event_worker(&store, scope, 8, 2)?;`。每次检查最多 8 个实例，最多同时处理 2 条事件。创建时不会启动线程、定时器或独立任务。

1. 生产者使用 `pool.enqueue_event(&inbox, &key, revision, id, input).await?`。inbox 是受信宿主使用的 InstanceStore 包装，拒绝租户、主体或会话不同的键。只有入队提交成功才发送唤醒信号。多个生产者可以克隆同一个 inbox。通道只保存一个无正文的待扫描信号，多条事件仍各自保存在原实例中。
2. 消费者由宿主持续等待 `worker.next_batch(&cancel).await?`。首次从头扫描，之后自动走完每一页。处理期间的新通知会在当前遍历结束后再从头扫描，避免遗漏游标之前的更新。Some 可能是空页，需继续等待。所有生产者释放且已触发的扫描完成后返回 None。逐项结果的含义见上一节。
3. 在等待中取消会返回 Cancelled。批内取消会等待已领取事件收尾并返回带 cancelled 标志的报告。继续使用同一消费者时换新令牌。遇到持久化错误先核对原状态，不要在错误循环里连续重试。
4. 名额已满、暂时撤权、通过其他连接写入或入队提交结果不明时，唤醒信号可能无法让该事件立即执行。确认条件恢复后可调用 `inbox.request_scan()?`。消费者离线时该方法返回 Unavailable，已成功入队的写入仍然有效。重启后重新创建消费者即可扫描。同一主机的跨进程通知见第 29 节。同机租户配额见第 32 节。后台重试和跨主机配额尚未实现。

运行 `cargo test --locked -p toma-storage-sqlite --test instances worker` 查看[唤醒与中断测试](../../integrations/storage/sqlite/tests/instances/worker.rs)。

## 19. 输出脱敏审计事件

当业务需要把多次调用按任务关联，同时让日志系统看不到提示词、调用参数和客户信息时，使用 `Runtime::audit`。下面用固定映射演示单个任务。实际系统由宿主的身份和任务服务分配非零数字代号，单独保护代号与真实身份的映射。禁止把密钥、手机号或原始用户 ID 转成数字后直接填入。

```rust
use toma::{AuditContext, AuditKind, Runtime, Scope};
use toma_mock::Echo;

let expected = Scope::new("demo", "operator", "session-1")?;
let runtime = Runtime::new(Echo).audit(
    move |scope, run_id| {
        if scope != &expected {
            return None;
        }
        AuditContext::new(8, 11, 23, 42, run_id).ok()
    },
    |event| {
        if let AuditKind::Ended { status } = event.kind {
            println!("run={} status={status:?}", event.run_id);
        }
    },
);
```

- 第一个回调在每次 Run 开始时调用一次。按顺序绑定进程实例、租户、主体、根任务和操作代号。例子用 run_id 作为当前进程内一次操作的代号。跨 Run 的同一业务操作应沿用稳定代号。不同进程或重启后更换 producer，使用 producer、run_id 和 sequence 识别单条记录。
- 显式启用 audit 后，如果映射返回 None，Runtime 返回 Denied，不分派模型或工具，也不把该次运行归到其他主体。宿主需在身份接入处单独记录未映射请求。未配置 audit 时原有接入方式不变。
- 第二个回调收到版本 1 的 AuditEvent。字段仅包含关联代号、步骤、序号、固定事件类型、状态和相关计量数值。工具名称、调用 ID、参数、模型内容、流式文本、错误原文和凭证均不进入该通道。Token 字段表示估算值及预留值。RunReport 的 Debug 也只显示运行编号、状态、步数和事件数。原始 RunReport、RunEvent 和 observe 回调仍属于受信边界。
- 单批处理及事件消费者返回的 BatchDelivery.run_id 可与当前进程的审计记录关联。Ended 表示运行结束，休眠提交结果仍须检查 BatchItem.result 与持久状态。审计通道不覆盖单独的 WriteRun 存储事务。
- 两个回调同步执行，需快速返回。对外写入请交给宿主控制的有界通道，明确满队列、持久化失败和访问控制策略。回调本身不保证投递。第 30 节介绍独立的 SQLite 归档与显式清理。防篡改和跨服务追踪尚未实现。只在回调接收端记录白名单字段，避免额外打印原始对象。

参见 [SDK 审计测试](../../crates/toma/tests/audit.rs)与 [SQLite 消费者关联测试](../../integrations/storage/sqlite/tests/instances/batch.rs)。

## 20. 给模型调用分配 Token 与费用额度

先为模型别名注册可信的输入估算器，并在适配器上配置输出上限。再绑定宿主账户。以下片段假定已有模型 provider、估算函数 estimate 和经过认证的 scope，费率为演示用整数。

```rust
use toma::{BudgetAccount, ModelBudget, Runtime, TokenRates};

let account = BudgetAccount::new(
    scope.clone(),
    ModelBudget { tokens: 10_000, cost_units: 40_000 },
)?;
let shared = account.clone();
let runtime = Runtime::new(provider)
    .token_counter("default", 8192, 1024, estimate)?
    .model_meter("default", TokenRates { input: 2, output: 5 }, move |who| {
        (who == &scope).then(|| shared.clone())
    })?;
```

多用户宿主可用账户表替代闭包内的单个账户。按已认证的租户、主体和会话查找，复用同一账户的克隆。每次创建新账户会重置总额。模型可选多个别名时，每个允许访问的别名都应接入相应费率和共享账户。账户绑定缺失或三项身份任一不符返回 Denied。

| 约束 | 有效范围 | 处理方式 |
| --- | --- | --- |
| token_budget | 一次请求 | 预留输出空间后，按完整问答裁剪历史 |
| run_budget | 一次 Run 内的全部模型请求 | 累计限制 Token 和费用，可选。子模板不能放宽或移除父模板的限制 |
| BudgetAccount | 在进程内复用该账户的所有请求 | 共享余额，跨会话轮次、父子实例和并发执行生效，调用 remaining() 查询 |

例如 SDK 的 `Agent::builder("desk").run_budget(3000, 9000).build()?` 等价于以下配置。

```toml
[agent]
name = "desk"

[agent.run_budget]
tokens = 3000
cost_units = 9000
```

- 费用按裁剪后的输入估值乘输入单价，加上适配器输出上限乘输出单价。输入估为 3、输出上限为 4 时，按上面的费率总共预留 7 个 Token 和 26 个费用单位。即使上下文为输出保留了 1024 个位置，也只按上限 4 计算。宿主自行选择统一的费用单位和整数费率。
- 声明 run_budget 却没有绑定计量器、计量器缺少估算器或适配器未声明输出上限，均返回 UnsupportedModel。计量开启时估值为零返回 InvalidInput。余额不足或算术溢出返回 BudgetExceeded，不扣减任一额度，也不发送这次请求。此前的工具副作用仍然有效。
- 普通和流式请求共用同一条路径。通过检查后一次性预留两项额度，发出 ModelReserved 事件，再检查取消与授权。预留后发生取消、撤权、超时或提供者失败时，保留预留记录，避免在请求结果不确定时重复消费额度。预留值只用于限制调用，实际账单需另行核对。
- 进程内账户随进程退出而消失。休眠快照不保存余额。要求跨进程限额时，不能把重启后新建的账户当作原余额。

运行 `cargo test --locked -p toma --test runtime meter::` 查看[预算测试](../../crates/toma/tests/runtime/meter.rs)。

## 21. 让模型额度跨重启生效

对需要在进程重启后继续限额的任务，选择 `Runtime::stored_model_meter`。同一模型别名只允许安装一个计量器。内存适配器便于测试，SQLite 适配器可在进程之间复用同一本地数据库。先运行[工单分类示例](../../examples/model-budget/README.md)。

1. 宿主用 `BudgetKey::new(scope, account_id)` 绑定租户、主体、会话和账户。创建时只执行一次 `store.change_budget(&key, BudgetChange::Open(initial)).await?`。重复开户返回 Conflict。重启后按原键加载，禁止遇到错误就新开账户。
2. 为模型别名配置 token_counter、输出上限和 stored_model_meter。宿主回调接收作用域、进程内 Run ID、步骤号，返回账户键与稳定的预留 ID。ID 必须由受信宿主为一次具体模型调用分配，重试保持不变。同一账户内跨模型别名也不能复用。避免单独使用重启后会重复的 Run ID、步骤号或模型给出的调用 ID。账户 ID、预留 ID 和模型别名均需非空、无控制字符且不超过 256 字节。
3. Runtime 先检查权限和单轮额度，再等待共享账户提交。提交后重检取消、时限和授权，通过后才调用模型。申请时缺少账户或作用域不符返回 Denied。已存在的预留 ID 即使金额完全相同也返回 Conflict。余额不足返回 BudgetExceeded。记录达到 1024 条或超过 1 MiB 时返回 BudgetCapacity，保留旧记录。
4. 若取消、超时或进程退出打断提交，事务仍可能完成。先停止对同一操作的自动重发，待存储完成后通过 `store.load_budget(&key).await?` 和 `state.find(id)` 核对。缺少 ModelReserved 事件不能证明没有扣减。预留记录也无法单独证明供应商是否实际执行了请求，结果不确定时由宿主核对外部凭据。

持久账户不自动退款，未与长期实例的休眠快照合并为一个事务。它保护同一账户下稳定 ID 对应的模型调用。工具幂等、完整任务恢复和供应商账单核对应分别处理。按宿主确认的用量核对持久预留见第 31 节。参见[存储规则](../../integrations/storage/sqlite/README.md)。

## 22. 固定声明式模板并在重启后重新授权

`AgentTemplate::pin` 把默认 ToolLoop 的完整 AgentDefinition、固定版本和允许的直接子模板清单存到 TemplateStore。相同名称、版本和内容可重复登记。同一版本更改指令、模型、权限、预算或允许的子模板会返回 Conflict，旧记录保持不变。子模板清单按名称和版本排序，工具与技能的声明顺序保留。

```rust
let agent = Agent::from_toml("[agent]\nname='support'")?;
let template = AgentTemplate::new(agent, "v1", allowed)?;
template.pin(&store).await?;
```

进程重启后从受信宿主配置取得预期定义与版本。以下片段与[运行示例](../../examples/sleeping-instance/main.rs)使用同一个 allowed 授权函数。先按完整定义和子模板清单验收，再把恢复的模板注册到绑定了当前运行时的实例池。

```rust
let expected = Agent::builder("support").build()?;
let template = AgentTemplate::restore(
    &store,
    &TemplateId::new("support", "v1")?,
    |definition, children| definition == expected.definition() && children.is_empty(),
    allowed,
).await?;
let pool = pool.register(template)?;
```

- 名称和版本各限 256 字节。模板按宿主目录共享，作用域授权仍由宿主控制。不同信任域需要独立目录或数据库。不要让模型选择存储文件、模板版本或授权规则。
- 恢复只读取精确版本。缺失或宿主拒绝返回 Denied，格式错误、身份不符或子模板重复返回 Storage。宿主需单独登记允许的子模板，创建时继续验证父子关系及权限收缩。
- 模板包含指令原文，禁止放入密钥与客户数据。使用 `strategy(...)` 显式绑定的 Rust 策略无法从声明恢复，pin 返回 Config。模型、工具、沙盒、策略、授权回调和账户需要宿主单独配置。存储中的能力名不会自动安装或授权实现。
- 普通 `InstancePool::register` 仍可用于仅在内存组装的模板。需要版本保护的应用应从首次注册起显式 pin，在每次重启后通过 restore 装载已批准版本。

固定流程使用 `AgentTemplate::new(agent, version, allowed)?.with_workflow(plan)?`。首次显式调用 `pin`，重启后通过 `AgentTemplate::restore_workflow(&store, &id, expected_plan, accept, allowed).await?` 复核整份流程。模板内的固定参数也会写入存储。参见[重开数据库后处理工单](../../examples/pinned-workflow/README.md)。

若需在固定流程内部保存进度，使用 `InstancePool::create_workflow` 创建记录，每次用 `advance_workflow` 推进一个动作。恢复时读取 `WorkflowStore::load_workflow`，仅对 Ready 的普通动作使用读取到的修订号。遇到 Write 或 WaitingWrite 时改用 `workflow_approval`。参见[审批后创建跟进单](../../examples/write-workflow/README.md)。Completed 可通过 `read_workflow_output` 重新验权交付。InFlight 必须停止自动重试，核对后才可终结。见[动作检查点](../architecture/workflow.md)和[重启示例](../../examples/resumable-workflow/README.md)。

需要人工验收时在计划末尾加入 `WorkflowStep::Approval`。以 `WorkflowReport.phase` 判断是否等待决定，不能仅判断 next_action。审核接口要求原快照与认证后的审核人。拒绝将终止交付，批准后仍需重新验权读取。参考[重启后审核教学反馈](../../examples/reviewed-workflow/README.md)。

运行 `cargo test --locked -p toma-storage-sqlite --test templates` 复现[模板契约、并发登记和撤权测试](../../integrations/storage/sqlite/tests/templates.rs)。

## 23. 在模型回复和工具执行之间暂停

选择[逐动作执行示例](../../examples/resumable-loop/main.rs)时，先按第 22 节固定模板，并把当前已授权的模板注册到实例池。同一个持久化地址必须指向同一个受信模板目录。宿主保存稳定的 RunKey，其中包含已认证作用域、实例、业务任务和运行标识。创建时只提交输入。

```rust
let key = RunKey::new(scope, "desk-1", "case-7", "run-1")?;
let id = TemplateId::new("support", "v1")?;
let revision = pool.create_loop(&store, &key, &id, "Ticket 7", &cancel).await?;
let step = pool.advance_loop(&store, &key, revision, &cancel).await?;
```

若 step.next_action 为 Some(ActionKind::Tool)，请求和调用 ID 已保存，工具还未执行。此时可以关闭连接。恢复时重新绑定运行时并核对模板，导入 LoopStore 读出同一 RunKey 的检查点。只有 Ready 可以用当前修订号推进，每次调用只执行一步。

```rust
let state = store.load_loop(&key).await?.ok_or(Error::Denied)?;
if state.phase() == LoopPhase::Ready {
    let next = pool.advance_loop(&store, &key, state.revision(), &cancel).await?;
    // 只有 next.output 为 Some 时才向业务交付。
}
```

- Completed 无须继续推进。若交付回执丢失，按第 25 节重新读取。出现 Conflict 或提交回执不明时先重新读取。遇到 InFlight 停止自动推进，核对外部证据和预算预留。不要删除快照或生成新运行键来绕开冲突。
- 单步事件沿用运行时观察器与审计。新增 RunStatus::Paused 枚举项，使用穷尽匹配的调用方需处理它。事件不能替代持久化回执。
- 模板声明了 run_budget 时使用第 21 节的持久计量入口。步骤号累加，暂停时间计入绝对截止时间。独立写入见第 11 节。循环内审批、执行和结果回传见第 26 至 28 节。
- 运行 `cargo test --locked -p toma-storage-sqlite --test loops` 和 `cargo run --locked -p toma-storage-sqlite --example resumable-loop` 验证。存储、隐私与错误处理见[检查点协议](../architecture/tool-loop.md)。

## 24. 核对并终结中断的动作

适用于第 23 节的 LoopPhase::InFlight。先确认旧执行者已经退出或无法再对外操作，并在业务系统查证模型请求、预算预留及工具副作用。只凭租约到期、进程失联或缺少回执无法确认操作结果。证据不足时保留原记录，禁止重发。

1. 使用原 RunKey 读取当前 LoopState。核对 next_action、原始调用、修订号和当前业务凭据。禁止使用从模型或未经认证的请求中取得的审核人。
2. 在受信宿主内调用 `pool.close_interrupted_loop(&store, &key, &reviewed, &reviewer, evidence, confirm).await?`。evidence 为非空、无控制字符且不超过 256 字节的证据引用。confirm 接收审核人、RunKey、完整快照和引用，应核实审核权限、旧执行者已停止和证据一致后才返回 true。
3. 运行时要求审核人与原作用域同租户，固定模板仍匹配且当前授权有效。动作到期后仍可核对。并行提交成功时返回 Conflict，需重新读取。调用不会终止外部进程、执行工具、退还预留或确认业务成功。
4. 终态 Interrupted 可以读取 interruption_review()。steps() 仅统计已提交动作，review.step 指向中断的那一步。当前记录清空执行历史和绑定内容，保留原身份、模板、时间限制和核对信息。单独的模板、预算账户、外部凭据、数据库旧页与备份不受影响。

[子进程测试](../../integrations/storage/sqlite/tests/loops.rs)在工具已执行、结果未提交时退出，父进程先确认退出状态再核对。[竞争与损坏样本](../../integrations/storage/sqlite/tests/loops/review.rs)覆盖两个审核者、迟到结果、快照替换和撤权。

## 25. 在最终提交后恢复交付

当主机在最终提交和返回回答之间退出时，使用原来的业务标识重新打开存储并绑定当前权限、模板和运行时。受信宿主读取状态后，仅向业务调用方交付通过检查的返回值。

```rust
let state = store.load_loop(&key).await?.ok_or(Error::Denied)?;
if state.phase() == LoopPhase::Completed {
    let answer = pool.read_loop_output(&store, &key, state.revision(), &cancel).await?;
    // answer 可以是 JSON null。按业务请求标识去重后交付。
}
```

- 读取不会领取动作、增加步骤、重新预留费用或调用模型和工具。用尽步骤和模型预算后仍可读取。宿主应确保策略与结构化输出校验可以重复运行。
- 保留原截止时间。当前权限、模板绑定、审计映射或输出规则不通过时，禁止退回到低层 `LoopState::output()`。后者仅供受信存储检查，无法代替当前鉴权。
- 读取允许重复成功。下游交付需要自行去重。Interrupted 没有业务回答，InFlight 按第 24 节处理。Ready 即使有模型的最终候选值也须先完整执行验收步骤。

运行[示例](../../examples/resumable-loop/README.md)复现重开连接。运行 `cargo test --locked -p toma-storage-sqlite --test loops` 验证[进程退出](../../integrations/storage/sqlite/tests/loops.rs)和[恢复边界](../../integrations/storage/sqlite/tests/loops/output.rs)。

## 26. 由宿主挂起并审批循环中的写入提案

仅适用于已声明 write_tool 的固定模板。SDK 未自动向模型提供写工具描述。以下片段假设受信宿主已从 Ready 状态核对待处理工具请求，选定强类型工具、稳定操作 ID 和截止时间。提交后释放实例名额，人工审核期间无需持有连接或活跃实例。

```rust
let proposal = store.load_loop(&key).await?.ok_or(Error::Denied)?;
pool.loop_approval(&store, &key, &proposal, &tool, &cancel).await?
    .submit(operation_id, expires_at_ms).await?;
```

审核页面由受信宿主从最新检查点提取必要字段。保留审核人实际查阅的完整快照，审核提交时传回该快照，切勿用新版本替换。回调须检查同租户审核人的业务权限和确切的审批意图。审核结果不能来自模型。

```rust
let reviewed = store.load_loop(&key).await?.ok_or(Error::Denied)?;
let write = reviewed.pending_write().ok_or(Error::InvalidTransition)?;
// 审核人核对 write.intent()，由宿主提供 decision 和 may_decide。
let decision_record = pool.loop_approval(&store, &key, &reviewed, &tool, &cancel).await?
    .decide(&reviewer, decision, may_decide).await?;
```

- `decision_record` 是写入子状态。重新读取父记录获取新修订号。等待或批准阶段可以用新的绑定调用 `withdraw().await` 撤回。
- `WaitingWrite` 时 next_action 为空，务必检查 phase。已审批、拒绝和撤回均不向模型返回业务结果。独立写入服务不读取此处的申请。宿主继续执行时必须显式选择第 27 节的入口。
- 运行 `cargo test --locked -p toma-storage-sqlite --test loops approval::`。参见[测试实现](../../integrations/storage/sqlite/tests/loops/approval.rs)和[格式兼容说明](../../integrations/storage/sqlite/README.md)。

## 27. 执行已批准的写入或查证中断操作

重新读取同一父记录。宿主根据业务键和保存的操作 ID 找到原工具与当前权限。不能以新的任务、操作 ID 或另一套独立 RunStore 代替这份记录。

```rust
let state = store.load_loop(&key).await?.ok_or(Error::Denied)?;
let write = state.pending_write().ok_or(Error::InvalidTransition)?;
if matches!(write.phase(), RunPhase::Approved | RunPhase::Reconciling) {
    let result = pool.loop_approval(&store, &key, &state, &tool, &cancel).await?
        .resume().await?;
    // 用 result.phase() 区分已提交凭证、到期和尚未查到凭证。
}
```

- 只有已批准、未过期且预留提交成功的首次调用才可能进入 write。已领取的动作只允许 lookup。未查到凭证时返回 Reconciling，不会退回 Approved。
- 冲突、回执丢失和取消后都要重新读取。最后一个事件的回调也可撤权，因此接口报错不代表业务操作没有发生。父运行有效期内可继续查证。到期后保留原记录并由宿主核对外部系统。
- 子记录 Completed 只说明宿主保存了业务凭证。此时父循环仍为 WaitingWrite，历史中不含凭证。事件枚举新增 WriteRequested、WriteLookupRequested，需要更新穷尽匹配。

在仓库根目录运行 `cargo test --locked -p toma-storage-sqlite --test loops approval::dispatch`。测试用临时目录中的独立文件模拟外部系统，三个子进程分别在资格提交、业务写入和凭证提交后退出。[测试代码](../../integrations/storage/sqlite/tests/loops/approval/dispatch.rs)会验证重启时实际写入和查询次数。

## 28. 仅披露写入终态并继续循环

受信宿主应提取第 27 节的最新快照，确认业务规则允许把状态加入本次运行的后续模型请求。先用 `pending_write_status()` 检查拟披露的内容。无终态时不传值，不用成功或失败代替未知。下面的示例仅允许该业务操作已获得凭证时披露完成状态。

```rust
let confirmed = store.load_loop(&key).await?.ok_or(Error::Denied)?;
let step = pool.loop_approval(&store, &key, &confirmed, &tool, &cancel).await?
    .share_status(|target, write, value| {
        target == &key && write.intent().call.id == "create-7"
            && write.receipt().is_some() && value == &serde_json::json!({"status":"completed"})
    }).await?;
let next = pool.advance_loop(&store, &key, step.revision, &cancel).await?;
```

- 状态回传与模型调用各自提交。前者的 LoopReport.output 为空，next_action 为 Model。模型可能给出新提案，仍需按实际阶段处理。出现 Conflict 或回执不明时从原键重读。
- 支持多次不同的写入。用 `settled_writes()` 获取每次操作的工具步号和审批记录，限制原始数据的访问。后续中断终结将按第 24 节清理历史和归档。
- 开启审计时需要当前关联映射。事件穷尽匹配需处理 WriteStatusRequested。只有成功提交的状态才会出现在后续请求中。

运行 `cargo run --locked -p toma-storage-sqlite --example approved-loop` 验证[完整示例](../../examples/approved-loop/README.md)。格式和升级要求见 [SQLite 说明](../../integrations/storage/sqlite/README.md)。

## 29. 从同一主机的另一个进程唤醒实例

两个进程分别打开同一个本地 SQLite 文件，加载一致的模板，独立校验当前权限。按[本机适配器说明](../../integrations/communication/local/README.md)为每个作用域准备独立的私有 FIFO。以下两段代码分别放在各自的进程中。

接收端先注册管道，然后由宿主并发驱动两个 Future。一边循环等待 `receiver.receive_one().await?`，另一边从首次扫描开始持续等待第 18 节的 `worker.next_batch(&cancel).await?` 并处理每一项结果。

```rust
let (inbox, mut worker) = pool.event_worker(&store, scope, 8, 2)?;
let receiver = toma_local::UnixWakeReceiver::open(&path, inbox)?;
```

收到有效字节时 receive_one 返回 true 并请求扫描，未知字节返回 false。等待接收可取消。停止时释放接收端和其他 inbox 句柄，让消费者排空已触发的扫描，或通过取消令牌停止并等待在途批次结束。不要中途丢弃正在执行的 next_batch。

```rust
let sender = toma_local::UnixWakeSender::new(scope, &path)?;
let queued = sender.enqueue(&pool, &store, &key, revision, event_id, input).await?;
let committed_revision = queued.state.revision();
let hint = queued.notification;
```

返回 Ok 表示事件已经入库。提示丢失或管道满时，恢复后只需调用 `sender.request_scan()`。若入队本身返回错误，先按原实例键和事件 ID 核对状态。事件是否处理完成以持久记录为准。[完整测试](../../integrations/communication/local/tests/wake.rs)包含独立子进程提交和接收者离线两条路径。

若要转交已暂存的离线发件，使用同一发送端的批量接口。它使用发送端绑定的作用域，每页最多发出一个提示。

```rust
let batch = sender.flush_batch(&pool, &store, None, 8, &cancel).await?;
let report = batch.report;
let hint = batch.notification;
```

逐项处理 report.items，按第 17 节处理取消、撤权和后续页。hint 为 None 时没有可见的入队回执，不能据此重新提交。若提示发送失败，保留原提交结果，单独请求扫描。接收方启动时仍要扫描持久收件，覆盖发送进程在提交和提示之间退出的情况。

## 30. 独立保存审计事件并按期清理

第 19 节中的同步回调只做有界入队。宿主在单独的异步消费者里使用下面的接口。先从已认证的任务映射取得 AuditContext、原运行 ID 和不可更改的保留截止时间。不要直接按请求或模型传入的代号开放查询或删除能力。

```rust
let archive = toma_storage_sqlite::SqliteAuditArchive::open(&audit_path).await?;
let run = archive.run(context, run_id, retain_until_ms)?;
run.append(record).await?;
let first_page = run.page(0, 32).await?;
```

1. 审计使用独立文件和访问权限。每个 Run 从 Started 开始，按 sequence 递增提交。序号从零起，恢复执行后的第一步可以大于零。应为相同 Run 保证发送顺序。提交结果未知时可原样重试，遇到缺口先核对缺失事件，避免编造内容。业务快照提交与审计归档各自独立。
2. 每页起点包含在结果中，条数为 1 至 64。续页使用末条的 sequence 加一。空页只能说明该位置暂时无记录。判断采集完整性还要核对终态、已知事件总数、队列丢失及持久化错误。
3. 宿主单独授权清理，传入可信毫秒时间执行 `run.expire(now_ms).await?`。到期前会拒绝。到期后可清理已归档的完整或中断记录。成功删除返回 true，重复清理或尚未归档返回 false。保留期限是最早允许清理的时间，到期不会自动停止读取。宿主负责保存期限和需要处理的键，停止新收件并及时执行清理。

[完整示例](../../examples/audit-archive/main.rs)使用有界通道并检查丢失。访问边界、容量与清理限制见 [SQLite 文档](../../integrations/storage/sqlite/README.md)。

## 31. 用已核实的用量核对模型预留

第 21 节的预留只能证明取得过调用资格。宿主应先在外部核实供应商回执与具体账户、模型和预留 ID 的对应关系，再用账户内唯一的非零数字代号指向原件。不要保存原始密钥、提示词或账单，不要从模型输出推断用量。没有证据时保留未核对状态。

```rust
let state = store.load_budget(&key).await?.ok_or(Error::Denied)?;
let usage = ModelUsage::new(17, 4, 4)?; // 证据代号、实际输入、实际输出
let change = state.reconcile("ticket-7-v1/1", usage)?;
store.change_budget(&key, change).await?;
let saved = store.load_budget(&key).await?.ok_or(Error::Storage)?;
assert_eq!(saved.usage("ticket-7-v1/1"), Some(usage));
```

- 用原费率计算实际费用。Token 数和费用分别比较，只增扣超过预留的差额。较低的实际值或明确确认的零用量不会释放原预留。若任一差额超过余额，保存核对结果，对应余额降到零，overdrawn() 为 true。此后账户拒绝所有新预留，包括零费率请求。已取得调用资格的操作不会被撤回。
- 一条预留只接受一次确认。完全相同的核对可重试，不会重复扣减。更换证据、改变已核对的用量或将证据代号用于同账户另一条预留会返回 Conflict。原预留 ID 始终不能再次授权调用。核对绑定原账户与完整预留，不能转给其他作用域。
- 提交结果未知时重读 usage(id) 和 overdrawn()。若遇到算术溢出、容量限制或持久化错误，暂停该账户的新调用并在外部保留待核对证据。存储错误本身不会自动冻结账户。对所有调用进程使用同一持久账户才能共享限制。
- 该接口不改写某次 Run 的局部预算或 ToolLoop 的历史步骤，也不自动读取真实账单。它按宿主整数费率计算，不覆盖供应商折扣、缓存阶梯价格等计费规则。

运行[模型预算示例](../../examples/model-budget/README.md)，查看重开、重复确认和超额后的行为。

## 32. 为同一主机上的实例池共享租户上限

默认按池计数。Linux 宿主可以在首次创建实例之前给每个池安装一个 InstanceQuota。先按[本机适配器说明](../../integrations/communication/local/README.md)准备固定私有目录。若 shop 的目录中有 0、1、2 三个文件，各池合计最多同时持有该租户的三个实例。某个池自己的上限若为二，该池仍最多持有两个。

```rust
let quota = toma_local::LinuxInstanceQuota::default()
    .bind("shop", &shop_slot_directory)?
    .bind("support", &support_slot_directory)?;
let pool = InstancePool::new(&runtime, limits)?
    .shared_quota(quota)?
    .register(template)?;
```

模板原有授权和能力检查仍然执行。共享配额只接收经过认证的租户标识。根实例、子实例、长期实例创建与唤醒及使用同一实例池的循环动作都受限。休眠和单纯入队不长期占用名额。直接使用 Runtime 或独立 WriteRun 不经过该池。

- 框架在领取事件之前申请名额。满额时检查批次中的 Full 和数据库状态，确认仍为 Queued 后，等容量恢复再请求扫描。不可重新入队同一事件。
- 取消或到期后仍需释放实例句柄。若执行进程中途退出，其他任务可重新使用空出的名额。原事件若已进入 Processing，按第 15 节核对，不要直接重放。
- 自定义 InstanceQuota 时，try_acquire 返回的对象应在释放时归还名额。准入不得等待可用名额。回调期间撤权或随后本地池满额时，框架会释放已获取的对象。参见[准入测试](../../integrations/communication/local/tests/quota.rs)。

## 33. 在知识问答中核对本次引用

使用 SDK 的 KnowledgeBase 登记宿主允许导入的完整片段。来源、版本和片段名将进入工具结果，使用可公开的代号。来源中的文字是参考资料，不应直接拼入系统指令。示例中的固定授权仅适合演示，实际服务须检查当前身份、用途、资源版本与披露权限。

```rust
let mut lessons = KnowledgeBase::new(|_, purpose, id| {
    purpose == "review" && id.source == "physics" && id.version == "v2"
});
let id = Citation {
    source: "physics".into(), version: "v2".into(), fragment: "water".into(),
};
lessons.insert(&scope, "review", id, "Evaporation turns liquid into gas.")?;
let result = lessons.search(&scope, "review", "evaporation", 4, 2048)?;
let rows = result.read(&scope, "review")?;
```

1. 插入绑定完整 Scope 和用途。同一绑定和引用允许重复登记相同原文，换正文必须换版本或片段名。登记前的来源审核由宿主负责。内存目录最多 4096 个片段，每段原文最多 8192 字节。身份、用途、来源、版本和片段代号各限 256 字节且不能包含控制字符。
2. 检索先按租户、主体、会话及用途精确过滤，再调用当前授权函数。只有通过授权的片段参与匹配与排名。查询不超过 512 字节，按空白分割后最多 16 个不同词项。按命中的不同子串数降序排序，只对 ASCII 忽略大小写。同分时按来源、版本、片段名升序。中文可用空格分隔多个检索词。
3. 返回上限为 1 至 32 段，原文字节预算为 1 至 65536 字节。跳过放不下的完整片段，不截断原文。引用、JSON 编码、历史和工具协议仍占用上下文，需要另外设置请求预算。空结果不能作为生成有来源答案的依据。
4. 每次请求单独保管 Retrieval。read 在交给工具时复核全部候选权限。模型只返回引用列表，宿主用 `result.verify(&scope, "review", &references)?` 解析为原始片段。空引用、重复项、伪造来源、版本错误或本次未选入的片段都会被拒绝。交付前若任何候选撤权，整组结果作废。旧结果不会自动看到后来加入的片段。
5. 授权检查不能撤回已经交出的内容。不要把旧工具历史复用于失去权限的会话。当前实现没有外部索引、自动分词或语义检索。若另外允许自由文本作答，业务仍须验证回答是否与证据相符。

[教育助手示例](../../examples/lesson-evidence/main.rs)展示只读工具、结构化输出契约和交付前复核。运行 `cargo test --locked -p toma --test knowledge` 查看[引用与隔离测试](../../crates/toma/tests/knowledge.rs)。

## 34. 保存、纠正和删除经审核的事实

由宿主决定一条候选是否值得保存、是否获得授权、是否含敏感信息、什么时间过期。用 MemoryBank 显式操作，Runtime 不会自动把聊天正文写入记忆。MemoryKey 绑定完整 Scope、用途与名称。相同主体的不同会话不会互相读取。要跨重启使用，请复用相同的受信作用域和 SQLite 文件。

```rust
let key = MemoryKey::new(scope, "review", "lesson-level")?;
let current = bank.recall(&store, &key).await?;
let revision = bank.remember(&store, &key, current.revision, approved_fact).await?;
let retired = bank.forget(&store, &key, revision).await?;
```

- 用 `MemoryBank::new` 注册授权回调。Read 控制查询，Disclose 控制当前值是否能交付，Save 检查候选的价值、来源、版本和敏感性，Forget 独立授权删除。实际调用方身份与键由宿主绑定。读取在等待存储前后检查，写入在提交前再次检查。回调可能在阻塞工作线程及事务内执行，须快速返回且不能重入存储。
- MemoryFact 含 source、version、text 和 expires_at_ms。来源与版本由宿主核实，不能仅凭模型填写的字段授权。正文最多 8192 字节，标识符非空且最多 256 字节。业务版本与存储修订号独立。默认时钟使用 Unix 毫秒时间，测试可由 with_clock 注入可信时钟。
- 未使用的键修订号为 0。创建后从 1 开始，纠正和删除必须提交原修订号。Conflict 时重读并重新判断，切勿把旧操作自动换成新修订号重发。提交回执未知时同样先重读。使用者负责各作用域的条目数量与访问控制。
- 到期时间包含边界。到期后读取只返回修订号和空值，不能原位续写。使用 forget 显式清除原文与来源，删除标记防止重放。过期隐藏依赖可信时钟，时钟回拨前应先清理到期记录。删除不会撤回已发送的内容或清空其他历史。业务确需重新收集时须重新验证并分配新键。

[课程记忆示例](../../examples/lesson-memory/main.rs)展示写入、重开、纠正和删除以及迟到请求。完整约束见 [SQLite 说明](../../integrations/storage/sqlite/README.md)。

## 35. 为一次问题选择知识和记忆

第 33 节检索得到 hits 后，可以把授权片段与第 34 节的少量事实组装为一条 JSON 用户输入。只传入本次服务确实需要且允许交给模型的键。不要把其中的原文拼入系统指令，或让模型决定身份与用途。

```rust
let request = EvidenceRequest::new(&hits)
    .with_memory(&bank, &store, &keys)?
    .prepare(&scope, "review", "Explain evaporation", 2048).await?;
let input = request.input(&scope, "review").await?;
let report = runtime.run(&agent, &scope, input).await;
let refs: Vec<Citation> = serde_json::from_value(report.output?)
    .map_err(|_| Error::InvalidOutput)?;
let originals = request.verify(&scope, "review", &refs).await?;
```

- 宿主需让 Agent 按约定提交引用列表。可省略 with_memory，启用时显式给出 1 至 16 个不同键。所有键必须与检索的 Scope、用途完全一致。不存在或过期的值不加入输入，拒绝授权与存储失败会终止组装。
- 输入上限为 1 至 65536 字节。先保留问题和 JSON 结构，连它们都放不下时返回 ContextLimit。然后按检索顺序加入完整知识片段，最后按宿主指定顺序加入完整记忆。跳过放不下的项。计入标点、来源、版本、修订号及转义开销。记忆键、身份和到期时间不会作为字段传递。正文仍可能含敏感信息，Disclose 回调必须检查披露条件。
- 这个上限只约束传给 run 的输入本身。实际请求的指令、工具和历史仍执行 Runtime 原有的整包字节与 Token 检查。一次组装不能替代这些限制。
- input 在发送前、verify 在交付前重新读取已选记忆并复核检索权限。被裁掉的引用不可用。记忆被纠正、过期、删除或权限变化时丢弃本次草稿，重新评估授权与输入。多键读取没有跨记录事务，不保证复核后的授权一直有效，不能撤回已发送的数据。对需要即时撤销的任务应由宿主串行协调数据变更与披露。

[课程记忆示例](../../examples/lesson-memory/main.rs)包含删除后的拒绝路径。运行 `cargo test --locked -p toma --test evidence` 验证[转义、字节边界、撤权和内容变化](../../crates/toma/tests/evidence.rs)。

## 36. 把单份 Skill 参考资料作为可核验的知识

沿用第 10 节的只读 SkillCatalog，宿主为每份获准的资料指定技能、版本、公开片段名和相对路径。固定配置只由宿主控制。不要把路径选择、版本声明或登记回调交给模型。

```rust
let reference = SkillReference::load(
    &catalog, "summary", "v1", "status", "references/status.md",
)?;
reference.index(&mut knowledge, &scope, "support", approve_reference)?;
let hits = knowledge.search(&scope, "support", "pending", 1, 256)?;
```

- load 同步复核已发现技能的元数据，沿用目录句柄与路径约束。只接受 references 目录内的 UTF-8 文本。内容最多 8192 字节，除换行、回车和制表外不得含控制字符。版本和公开片段名分别为 1 至 128 个 ASCII 字符，首字符为字母或数字，后续可含点、连字符和下划线。底层 read_resource 仍支持显式读取 assets。
- approve_reference 接收作用域、用途、Citation 和这次加载的原文。宿主核对可信版本和实际内容后再批准登记。模型可见引用由 skill:summary、v1、status 组成，不含目录路径字段。已加载文本在对象内固定，同一绑定和引用不能覆盖成另一份原文。
- 登记许可和使用许可分别检查。KnowledgeBase 仍须在检索及交付时核对当前权限。可用第 35 节的 EvidenceRequest 控制字节上限。资料作为数据处理，既不拼入系统指令，也不执行脚本或额外开放工具。宿主须检查原文本身是否包含私密信息或不受信指令。

运行 `cargo run --locked -p toma --example skill-agent` 查看[完整示例](../../examples/skill-agent/main.rs)。运行 `cargo test --locked -p toma --test skill_reference` 验证[未授权工具、撤权、内容替换与资源边界](../../crates/toma/tests/skill_reference.rs)。

## 37. 通过嵌入式 MCP 显式导出一个 Agent

需要让另一个受信调用方按工具协议使用某个 Agent 时，先审查其模型、工具和输出范围，准备专用 Runtime。以下代码假定宿主已经认证 scope，并提供持续检查当前身份与公开别名的 authorize 回调。

```rust
let server = std::sync::Arc::new(
    toma_mcp::Server::new(authorize)
        .export("lookup", "Look up an authorized ticket", runtime, agent)?,
);
let client = server.client("support", scope.clone())?;
let available = client.discover().await?;
```

1. 列表按权限过滤。调用方仍须显式选择 support__lookup，核对输入输出 Schema，注册并配置 Agent 的工具白名单。不要跨主体复用已发现的工具目录。服务端不自动公开 Runtime 中的任何其他工具。
2. 服务端授权回调接收 Scope 和公开别名，必须快速且可重复调用。每次调用通过 Runtime::run_authorized 独立执行，保留原策略和动作授权检查。服务端没有自动继承调用方的实例名额、共享预算、父任务或取消树。应在两端分别配置资源限制，避免相互递归导出。
3. Server::handle 仅供受信宿主在独立认证和限制输入帧后使用。当前未提供外部监听、OAuth、可靠重试或通用 Toma Server 部署。状态不明时不要根据请求 ID 重新执行副作用。

使用 HTTP 时可将相同的目录交给 HttpEndpoint，并设置宿主凭据查询、并发上限和超时。参见[进程内往返](../../examples/mcp-agent/README.md)、[HTTP 授权调用](../../examples/mcp-http/README.md)和[协议限制](../../integrations/tools/mcp/README.md)。

## 38. 使 Agent 按任务选择 Skill

注册表由宿主提供。原有 `.skill("name")` 与 `skills` 继续常驻。大目录可改用 `Runtime::skill_catalog`，首次发现只解析头部。每次运行需要的正文由 Runtime 在阻塞线程读取，已用 `Runtime::skill` 注册的正文则直接复用。目录与内存技能重名时拒绝注册。

| 模式 | AgentBuilder | TOML 数组 | 触发条件 |
| --- | --- | --- | --- |
| Always | `always_skill` 或 `skill` | `skills` | 每次运行前按声明顺序加入指令 |
| OnDemand | `available_skill` | `available_skills` | 模型先搜索，再从最近结果中选择 |
| Explicit | `explicit_skill` | `explicit_skills` | 宿主为本次运行显式点名。模型不能搜索这组技能 |

同一名称只能出现在一个模式中。示例假设受信目录已有三份同名子目录和各自的 SKILL.md，provider 支持工具调用，scope 已由应用认证。

```rust
let catalog = SkillCatalog::discover("approved-skills")?;
let runtime = Runtime::new(provider)
    .skill_catalog(catalog)?
    .skill_access(|s, name| s.tenant == "demo" && (name != "review" || s.subject == "lead"))?;
let agent = Agent::builder("desk")
    .always_skill("baseline")
    .available_skill("returns")
    .explicit_skill("review")
    .max_context_bytes(32_768)
    .build()?;
let report = runtime.run_with_skills(&agent, &scope, "复核本次退货申请", &["review"]).await;
```

普通 `run` 不选择 Explicit 技能。Session 和 AgentInstance 也提供 `send_with_skills`。把用户显式选择解析成已核准的名称后再传入。用户消息中的文本不会自动切换模式。子模板只能在每个模式内缩减集合。普通工具、资料别名和隔离脚本各自授权。

### 模型看到的四个工具

- `skill_search` 仅检索当前 Agent 获准且尚未激活的按需技能。query 是最长 256 字节的非空字符串。按名称精确匹配、名称或描述含关键词打分，同分按名称排序。最多 8 个结果，传入 `*` 可查看前 8 个。工具较多时使用更具体的关键词。
- `skill_activate` 只允许最近命中的未激活名称。正文进入下一次模型请求的 instructions，位于基础指令之后、输出契约之前。正文不重复作为工具结果发送。搜索和激活各需一次模型决策，常用短规则适合常驻。
- `skill_read_resource` 需要宿主通过 `skill_resource(skill, alias, path, allowed)` 绑定资料、Agent 通过 `skill_resource(alias)` 允许访问，并通过作用域检查。路径由宿主固定在 references 或 assets 内。仅接受非空、最多 8192 字节的 UTF-8 文本，控制字符仅允许制表和换行。内容只进入匹配调用的工具结果。作为版本化证据引用时，使用第 36 节的 SkillReference。
- `skill_run_script` 需要宿主通过 `skill_script(skill, sandbox, approve)` 绑定已审核的隔离实现和逐次批准函数，Agent 还需声明 `isolated_tool(script_name)`。脚本名来自 Sandbox 的 spec。运行时检查外层调用和实际脚本对应的策略，只将内部 JSON 参数交给沙盒。沙盒负责校验具体输入、限制执行资源和输出，并在取消时清理。直接调用脚本名、改用普通工具注册或缺少授权都会失败。批准函数须快速完成，涉及持久化审批的写操作仍走写入工作流。

两个资源入口只在相关技能激活后提供。资源和脚本别名使用 1 至 64 个 ASCII 字母、数字、下划线或连字符。模型不能传文件路径、切换可执行文件或选择宿主命令。启动时可用 `catalog.script_bytes` 从 scripts 取得有界字节，核对版本后绑定到后端。不要把目录中的脚本直接交给宿主 Shell。业务方负责固定只读目录和审核正文，头部校验无法发现保留名称和描述的正文替换。

### 作用域和兼容性

四个入口各自占用一个工具步骤，必须单独调用。它们可与普通工具检索共存。参数、可见工具定义、指令和结果均纳入既有上下文检查。独立的 `skill_access` 和资料访问回调会重复执行，必须快速、无副作用。已披露的技能或资料在运行中撤权，会阻止再次送入模型。无法撤销已发出的请求。带交互技能或动态授权的流式运行会隐藏中间文本预览，最终交付沿用原有校验。

一次运行结束后丢弃检索结果、临时激活和相应远端续接句柄。Session 仍按原规则保留成功的用户问答，先前答案可能包含资料摘录，宿主应在身份或可见范围变化时替换会话。普通 OpenAI Responses 可在同次任务内继续使用 previous_response_id。方舟显式缓存绑定指令，动态激活后改用本地历史重新建立缓存。回环测试只验证请求转换。

动态检索、资源和脚本适用于普通 ToolLoop。自定义策略不能使用这些交互入口。持久化动作检查点仅保留预加载的静态 Skill，拒绝不可恢复的临时选择、目录绑定及动态访问策略。未改变存储格式，新增的空数组省略序列化。Rust 代码若直接构造 AgentDefinition，需补齐三个新字段。穷举事件时需处理 SkillActivated。受信观察者能看到技能名和模式，审计投影只保留模式。

[可运行示例](../../examples/progressive-skills/README.md)演示四步。相关实现见[目录](../../crates/toma-skill/src/catalog.rs)、[运行时](../../crates/toma-runtime/src/skills.rs)及[测试](../../crates/toma/tests/progressive_skills.rs)。

## 39. 按日志级别查看提示词和工具参数

从仓库根目录运行离线示例。内置日志写入标准错误，标准输出仍是原来的业务结果。CLI、本地服务和下列示例启动时读取一次 `TOMA_LOG`，未设置时默认关闭。

```bash
# 只看步骤、模型请求和工具执行概况
TOMA_LOG=debug cargo run --locked -q -p toma --example custom-tool

# 同时看提示词、参数、结果和最终答复
TOMA_LOG=debug,payload=trace cargo run --locked -q -p toma --example custom-tool

# 限定在 Skill 操作和内容，跟踪检索、激活、读资料和调用脚本
TOMA_LOG=skill=debug,payload=trace cargo run --locked -q -p toma-wasmtime --example progressive-skills

# 只看详细执行轨迹，关闭正文
TOMA_LOG=trace,payload=off cargo run --locked -q -p toma-cli -- run examples/hello-agent/agent.toml "你好"
```

| 级别 | 在前一级基础上可看到的内容 |
| --- | --- |
| `off` | 关闭 |
| `error` | 模型、工具、存储、协议和沙盒故障的错误分类 |
| `warn` | 权限拒绝、输入问题、预算和超时 |
| `info` | 运行开始、结束、状态、耗时和取消 |
| `debug` | 请求轮数、候选工具数、调用耗时、Skill 激活、上下文裁剪、用量、写入阶段和适配器状态 |
| `trace` | 动作提议、Token 估算和更多执行细节。仅当 `payload` 达到该级别时才输出正文 |

各模块使用相同的过滤规则。可以指定一个全局级别，再用逗号分隔模块覆盖项，如 `warn,model=debug,tool=debug`。没有全局级别时，其余模块关闭。可用模块为 `runtime`、`model`、`context`、`tool`、`skill`、`policy`、`write`、`sandbox`、`openai`、`mcp`、`payload`。也接受完整名称，如 `toma::payload=trace`。未知模块、未知级别和重复设置会报错，避免误开正文。内置后端只输出这些目标，第三方 HTTP 调试日志不会随之开启。

按 `run` 和 `step` 查找同次运行的记录。每条正文的 `data` 是单行 JSON。运行时将指令与本轮有效历史记为 `prompt`，包括已加载的 Skill 指令。历史中的工具调用用占位符表示，参数和结果分别查看 `tool_call`、`tool_result`。已通过输出检查的普通答复记为 `answer`。独立写入路径在已批准后、尝试预留写操作时记为 `write_arguments`，用 `revision` 对照写入阶段。看到参数不代表操作成功。日志不会复制完整供应商 HTTP 报文或逐个输出流式片段。

### 嵌入自己的应用

已安装 Rust `log` 后端时，直接在宿主过滤 `toma::` 下的目标。尤其要检查宿主的全局 `trace` 是否也会打开 `toma::payload`。SDK 不会自行安装全局后端。没有后端时，在入口调用一次 `toma::init_logging_from_env()?`。也可显式初始化并保留控制句柄，在程序运行中切换级别。

```rust
let logs = toma::init_logging("warn")?;
logs.reload("debug,payload=trace")?;
// 复现目标请求后恢复原级别。此设置对进程内的所有请求生效。
logs.reload("warn")?;
```

更新失败会保留原配置。内置后端不会在运行中重新读取环境变量。

### 密钥和业务数据

正文在传给日志后端前单独复制并脱敏。嵌套对象中的 `api_key`、`accessToken`、`password`、`Authorization`、Cookie 等敏感值替换为 `*`，例如 `{"order_id":123,"api_key":"*"}`。也识别文本中的常见赋值、Bearer、常见密钥前缀和带查询串或用户信息的 URL。OpenAI、Responses、Anthropic、Gemini 会遮盖已配置的密钥。本地服务会遮盖已登记的授权令牌。多模态输入的非文本部分只记为 `[media]`。每条正文最多 32 KiB，嵌套超过 16 层或超出预算时用 `[omitted]` 省略。

对于自定义服务的无标记密钥，用 `Runtime::new(model).redact_log_secret(secret)?` 逐项登记。自定义 Provider 可实现 `ModelProvider::mask_credentials`，对收到的 `LogText` 调用 `mask`。无法靠格式识别任意无标记或经过变换的秘密。正文仍可能含客户数据、内部规则和文件内容，建议只在受控环境短时开启，限制日志访问和保留时间。诊断脱敏不修改模型和工具的实际输入输出、CLI 标准输出、审计或检查点。

## 40. 用时间线排查 Skill、工具和调度过程

从仓库根目录执行以下命令。查看器使用 Python 3 标准库，示例模型在本地运行。第一次执行会编译 Rust 依赖。

```bash
python3 scripts/trace.py --demo plan
python3 scripts/trace.py --demo skills --focus skill
python3 scripts/trace.py --demo orders --run 1 --step 4 --payload
```

| 示例 | 可以核对的过程 |
| --- | --- |
| `plan` | 发布两项计划、检索并激活订单规则、查询发货状态、更新计划直至两项完成 |
| `skills` | 候选得分、目录加载、指令增量、资源读取、脚本审批与 Wasmtime 执行 |
| `orders` | 检索支付和配送工具、确定并发上限、各自完成、按提议顺序回填结果 |
| `events`、`worker` | 扫描页、并发配额、投递结果、下一页、等待与唤醒 |
| `workflow` | 认领动作、执行、暂停、保存检查点、确定下一动作 |

### 接入自己的运行日志

沿用第 39 节的初始化方式。内置后端新增 `scheduler` 和 `plan` 两个目标。`flow=trace` 同时选择 runtime、model、scheduler、plan、tool、skill、policy 和 write。单独设置的目标优先，其次是 flow，最后是全局级别。仅设置 flow 不开启正文。全局 `trace` 仍会开启所有目标，包括正文。

```bash
# 只收集执行过程，保留标准输出
TOMA_LOG=flow=trace cargo run --locked -q -p toma --example order-lookup 2>toma.log
python3 scripts/trace.py --run 1 < toma.log

# 同时记录正文，只回看第 2 步
TOMA_LOG=flow=trace,payload=trace cargo run --locked -q -p toma --example plan-trace 2>toma.log
python3 scripts/trace.py --run 1 --step 2 --payload < toma.log
```

查看器逐行读取内置后端的标准错误，可通过管道实时查看。它不会重放操作。选择 `--focus skill`、`tool`、`scheduler`、`plan`、`model` 或 `payload` 可以聚焦单个模块。查看器默认隐藏正文，`--payload` 才显示已经记录的内容。回看时隐藏正文不会删除原日志里的数据，按第 39 节保护日志文件。使用演示模式时加上 `--payload` 会同时开启采集和显示。

### 怎样读懂执行顺序

- 看 `decision` 的触发输入、策略、提议动作、本步后的剩余步数和队列长度。`admitted` 表示通过初次检查，实际调用前仍有权限、取消和额度检查。自定义策略的输入类型只说明上一步发生了什么。记录中没有模型内部推理。
- 只对有权限且实际入选的 Skill 和工具输出名次。名称完全相等得 1000 分，关键词匹配名称得 4 分，匹配描述得 1 分。名称和描述同时匹配同一关键词只计名称分，最多取 16 个关键词。同分按名称排序。Skill 激活时显示指令增加的字节数，资源和脚本仅使用别名。每轮最多列出 32 个工具名，超出部分仅显示数量。
- 用进程内的 `run` 和 `step` 关联参数、耗时、结果和错误。同组并发调用各自使用调度时分配的步骤号。先结束的调用可能有更大的步骤号。整组成功后按提议顺序写回，失败时会看到失败和中断记录，未提交的结果不会进入历史。原有 RunEvent 与审计格式保持不变。
- 计划参数是模型的提议。`plan_published` 表示通过校验且接收方已确认，随后按索引展示各项状态。进度清单不赋予工具权限。查看计划文本和公开说明需开启正文。批次的 `batch`、`item` 和投递后的 `run` 可以关联事件和运行。检查点通过版本与阶段跟踪，保存成功后才记录下一动作。

调试信息包括受信注册名和权限范围内的别名。不会把调用 ID、事件 ID、存储游标或资源路径追加到过程字段。正文仍按第 39 节单独脱敏。
