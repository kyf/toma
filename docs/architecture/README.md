# 内核、模块与依赖

设计基线见 [ADR 0001](../adr/0001-foundation.md)。本文定义目标边界，交付情况以[路线图](../roadmap/README.md)为准。

```mermaid
flowchart TD
    App["业务应用 / CLI / Server"] --> SDK["toma SDK"]
    SDK --> RT["Runtime"]
    RT --> Engine["Strategy / Workflow"]
    RT --> Gate["鉴权、预算、审批"]
    Gate --> Model["模型与上下文"]
    Gate --> Tool["工具与沙盒"]
    Gate --> Team["消息与协作"]
    RT --> State["状态和事件"]
    Adapter["可选适配器"] -.实现接口.-> Model
    Adapter -.实现接口.-> Tool
    Adapter -.实现接口.-> Team
    Adapter -.实现接口.-> State
```

箭头描述调用方向或接口实现。核心包不得反向依赖任何具体适配器。宿主组装实例，SDK 只重导出常用契约和入口。异步 I/O 走 Tokio，注册边界使用动态分发，业务输入保持强类型。单一 Workspace 内各包独立，按需引入，开发者不必安装服务端或沙盒即可使用纯对话功能。

## 21 个核心 Crate

除 `toma` 外，表中短名对应 `crates/toma-<短名>`。最后一列是允许的依赖方向，不要求尚未实现的组件提前引入依赖。

| 模块 | 负责 | 依赖方向 |
| --- | --- | --- |
| toma | Builder、强类型入口、[工作区与工件权限](../../crates/toma/src/artifact.rs)、统一导出 | runtime 和各公共接口 |
| core | 基础契约、错误、事件、标识 | 基础序列化等通用库 |
| runtime | 运行状态机、检查、动作调度、[实例名额准入](../../crates/toma-runtime/src/instance.rs) | engine、workflow 和能力接口 |
| engine | 决策策略、单轮或多步推理 | core |
| model | 请求、响应、流、能力协商 | core |
| capability | 目录、来源、去重、可见性 | tool、skill、core |
| tool | 参数 Schema、注册与调用契约 | core |
| skill | 解析、发现、激活与资源管理，[SDK 显式登记参考资料](../../crates/toma/src/skill_reference.rs) | core |
| context | [多来源输入组装和授权复核](../../crates/toma-context/src/evidence.rs)、历史裁剪和请求预算 | model、memory、knowledge |
| memory | [记忆读写授权、修订、过期与删除](../../crates/toma-memory/src/lib.rs) | core、storage |
| knowledge | [按作用域和用途过滤、版本化片段与引用核验](../../crates/toma-knowledge/src/lib.rs) | core |
| workflow | [固定节点、条件与共同后续步骤](../../examples/fixed-workflow/README.md)，[写入审批](../../examples/write-workflow/README.md)与[交付审批](../../examples/reviewed-workflow/README.md) | engine、core |
| policy | 授权、拒绝、审批、改参后复审 | core |
| sandbox | 隔离后端、资源上限与清理契约 | core |
| communication | 地址、信封、Mailbox、[独占会话与主题订阅](../../examples/session-handoff/README.md)，[Unix 适配器](../../examples/unix-mailbox/README.md)复用同一路由器 | core |
| coordination | [团队委派、去重、汇总与取消](../../examples/team-delegation/README.md)，运行时将[持久委派](../../examples/stored-team/README.md)的领取与额度变更交给 storage，本地会话处理权由 communication 验证 | communication、core |
| storage | 快照、事件、[同库发件与收件](../../examples/event-outbox/README.md)、[模型额度预留与宿主核对](../../crates/toma-storage/src/budget.rs)和版本比较 | core |
| scheduler | [进程内事件唤醒](../../examples/event-worker/README.md)，[本机跨进程适配器](../../integrations/communication/local/README.md)驱动同一消费者，定时触发待实现 | core、storage |
| observability | [日志级别与过滤](../../crates/toma-observability/src/logging.rs)，[运行时正文脱敏](../../crates/toma-runtime/src/payload.rs)，[运行事件脱敏与关联](../../crates/toma-observability/src/audit.rs)，[独立 SQLite 归档](../../integrations/storage/sqlite/src/audit.rs)，[HTTP 追踪](../../examples/http-trace/README.md)由 Server 边界处理，供应商账单自动采集待实现 | core |
| eval | [有界场景集、业务断言与同集回归比较](../../examples/domain-eval/README.md) | core，测试可使用 SDK |
| macros | 生成工具注册与描述代码 | 宏解析依赖，避免反向依赖 SDK |

`integrations/` 下按 providers、tools、storage、sandbox、communication 分组。CLI 优先支持本地 TOML，[Server](../../apps/toma-server/README.md) 在同一实例池上处理 HTTP 请求和[单次写入恢复](../../examples/http-write-recovery/README.md)，宿主提供身份、导出授权和操作映射。[HTTP/1.1 适配器](../../integrations/communication/http1/README.md)在通信层解析已接收的流或驱动本机回环监听，不引入业务逻辑。[本机 Echo 子进程](../../apps/toma-local-server/README.md)作为独立应用装配同一 SDK、Server 和连接适配器，宿主控制版本注册表、作用域与逐别名授权。多个模板共用一个实例池和 Server，授权在身份解析后按完整作用域检查，在实例创建和执行时复核。[gRPC 适配器](../../integrations/communication/grpc/README.md)分别将 Protobuf 单次调用和邮箱请求交给同一个 Server 的运行与邮箱处理器。邮箱授权独立于模板授权，宿主固定两端地址，每次等待使用独立的回复通道。正文在身份和名额检查后读取，协议层不创建第二个实例池。管理平台后续独立演进。

## 模板定义与当前权限

[TemplateStore](../../crates/toma-storage/src/template.rs)使用名称和版本在一份宿主目录中定位不可变声明。内存与 SQLite 只负责有界字节的原子登记和按键读取。[Runtime](../../crates/toma-runtime/src/instance/template.rs)负责格式、完整字段、身份及子模板清单检查。持久化模板和长期实例快照各自独立，前者包含业务指令和能力别名，后者按作用域记录实例身份、历史和模板引用。

恢复模板时，宿主先验收定义和可委派的子模板，再绑定当前的实例授权函数。实例创建和动作执行仍检查当前主体与祖先授权。工具、模型实现、密钥和函数闭包不从存储加载。宿主必须固定这些外部绑定的版本，并在更新后重新验收。[长期实例示例](../../examples/sleeping-instance/README.md)演示如何在重建运行时后继续处理收件。

[工作流模板](../../examples/pinned-workflow/README.md)使用独立的格式 2 记录完整计划。宿主提供受信流程，Runtime 用它和验证过的定义重新编码，比对存储字节后才调用宿主验收函数。默认 ToolLoop 仍使用格式 1。两种模板不能相互恢复。固定流程与默认 ToolLoop 各自使用独立的动作检查点。

## 模型请求与额度

Runtime 按别名选择估算器、输出上限与宿主费率。上下文裁剪后才确定输入估值。每次调用先核对权限、取消与时限，再核对单次运行的两项余额。配置共享账户时，取得新预留后才能发出请求。请求实际发送前还要复核权限和取消，防止存储等待或事件回调期间发生撤权。

[本地账户](../../crates/toma-runtime/src/meter.rs)只在进程内共享。选择 BudgetStore 时，持久化明细与扣减共用一次提交。预留 ID 由宿主绑定具体业务操作，不能由模型指定。相同账户与 ID 只允许首次提交者发起一次调用。重启时需先查明原操作的状态。独立的预留记录不提供模型结果缓存、账单结算或整个任务的原子提交。参见[可运行示例](../../examples/model-budget/README.md)。

## 执行顺序与恢复

1. 固定定义和工具版本，绑定实例、作用域、任务、截止时间和预算。解析别名，缺少依赖时终止。
2. 从受权快照构建上下文，策略提出 Action。固定流程可以直接提出工具调用。支持的策略方向包括单轮、观察后再决策、先计划后执行、结果复核、固定工作流和协作。
3. 检查能力、参数、预算、权限和审批。拒绝时不运行工具。若改参，重新校验。批准凭证绑定租户、身份、目标、规范化参数、工具版本和时限，只消费一次。
4. 写入前保存待处理操作及稳定幂等键。匹配执行后端，记录结果与事件。模型工具结果必须匹配原调用 ID。按业务标准校验成果后才完成。
5. 恢复时比较状态版本并独占执行权。只读或已确认幂等的操作可有限重试。写入超时进入待核对状态，先查外部凭证。无法确定时等待核对，不承诺跨系统恰好一次。

```mermaid
stateDiagram-v2
    [*] --> Created
    Created --> Running
    Running --> Waiting: 等待工具、用户、审批或子任务
    Waiting --> Running: 验证结果并恢复
    Running --> Suspended: 保存快照
    Suspended --> Running: 获取租约
    Running --> Reconciling: 写入结果未知
    Reconciling --> Running: 核对完成
    Running --> Completed
    Running --> Failed
    Running --> Cancelled
    Running --> TimedOut
    Waiting --> Cancelled
    Waiting --> TimedOut
    Suspended --> Cancelled
```

模型与工具输出留在受控状态。实时 token 可以丢弃，关键动作和审批必须可靠记录。终态不可逆，到达终态的迟到消息只参与核对。取消执行不等于撤销外部副作用。以上为目标状态机，普通 run 只实现运行、完成、失败、取消和超时。[默认 ToolLoop](tool-loop.md) 与[固定工作流](workflow.md)可显式启用逐动作检查点。[单次外部写入的状态与事件](write-runs.md)单独持久化。

## 上下文与记忆

输入先按租户、主体、资源和用途过滤，再按相关性排序。预留输出、固定指令和当前目标的预算后，分配历史、检索、工具和记忆空间。优先保留关键事实和未完成动作。摘要标明来源，工具调用与结果成对保留，大结果外置并按需读取。模型切换需重新验证工具、结构化输出、流式、多模态、上下文与数据驻留要求，不能静默降低约束。

工作记忆、事件记忆、事实偏好与程序性经验各自管理。候选记忆经价值、授权和敏感性检查后写入，保留出处、版本、作用域、过期与删除机制。用户、会话、实例、项目、组织间不隐式共享。知识检索必须保留来源、版本、访问边界及可验证的引用。
