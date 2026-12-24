# ToolLoop 的动作检查点

## 适用范围

宿主显式使用 InstancePool 的 create_loop 和 advance_loop，按动作保存单次输入的默认 ToolLoop。模型、工具、沙盒、策略和输出校验走 Runtime 的同一执行函数。普通 run、多轮 Session、休眠实例 wake 与流式预览不自动创建这些记录。自定义 Rust 策略尚无可恢复协议，循环内的业务写入复用[单次写入协议](write-runs.md)，受信宿主须显式绑定和调用。

## 身份、权限与提交

RunKey 包含租户、主体、会话、实例、任务和运行标识。宿主从已认证会话构造它，恢复时六项全部保留。根据受信目录中已固定的 TemplateId 装配根模板。创建和恢复时使用当前宿主的模板授权、模型与工具注册表，核对模板声明、展开后的指令、工具 Schema、上下文上限、费率、输出上限、审计开关和策略数量。数量相同不能证明回调等价，别名也不能证明外部服务实现相同。宿主负责关联代码版本并重新绑定当前权限。

```mermaid
stateDiagram-v2
    [*] --> Ready : 创建输入
    Ready --> InFlight : 原子领取一个动作
    Ready --> WaitingWrite : 宿主提交写入申请
    WaitingWrite --> WaitingWrite : 审批、写入或核对
    WaitingWrite --> Ready : 宿主同意回传终态
    InFlight --> Ready : 提交模型回复或工具结果
    InFlight --> Completed : 提交验收后的最终结果
    InFlight --> Interrupted : 核对后终结
    Interrupted --> [*]
    Completed --> [*]
```

- 每次领取和每次提交各增加一个修订号。存储在同一个原子操作内比较先前读取的完整快照，然后按[状态转换规则](../../crates/toma-storage/src/tool_loop.rs)更新。不同连接竞争同一修订号时至多一个获得执行权。模型和工具运行期间不占用数据库事务。
- Ready 才能领取。先检查当前授权、上下文绑定、作用域、取消、时限、步数和待执行动作策略。成功领取后，运行时仍会在实际分派前复核。调用方不能在恢复时提供替代参数。历史必须从一个 User 开始，之后每次工具请求只匹配同一调用 ID 的一个结果，拒绝重复 ID。
- 每次 advance_loop 只执行一个动作。模型提出工具请求时先保存请求，工具执行后保存结果，再次请求模型。模型给出最终候选值后仍要通过独立的 Complete 步骤。首次交付使用 LoopReport.output，仅返回已提交的最终输出。中间步骤返回 None。JSON null 的成功输出是 Some(Value::Null)。
- 每个执行片段分配独立的进程内 Run ID，步骤号沿用整个循环。Ended(Paused) 表示本次分派产生中间结果，Ended(Completed) 表示完成了校验。事件在存储提交前产生，不能用作事务回执。通过宿主的业务操作代号、RunKey 和修订号关联记录。

## 额度与时间

创建时取模板与池中较紧的步数上限，以及从创建时间计算的较早截止时间。后续换池只能收紧，领取时保存新的上限。等待宿主推进也占用时间。使用可信墙钟，执行中的等待再受单调时钟保护。达到上限时仍保留快照，不自动新建运行。

使用模型计量时需要 stored_model_meter。计量器绑定稳定账户，预留 ID 由宿主从具体业务动作分配，不能只依赖进程内 Run ID。每个已确认的模型回复对应一次输入估值，读取时按原始费率与输出上限重新计算累计余额，防止重启重置。计量账户与动作提交使用各自的事务，出现 InFlight 时需同时检查[账户预留记录](../../examples/model-budget/README.md)。

## 在写工具提案处挂起

模型不能从模板声明中取得调用写工具的权限。正常工具目录不公布写工具，普通 advance_loop 始终拒绝写入别名。若模型返回匹配已声明写工具的提案，受信宿主可以检查它，并显式使用 `loop_approval` 绑定当前的强类型 WriteTool。不能从模型消息取得审批人或业务操作标识。

- 一份申请绑定原 RunKey、整个父快照、模板版本、工具版本、原调用名称和参数。模型调用 ID 留在历史里，写入操作 ID 由宿主提供。对两种调用 ID 分别检查策略。强类型往返必须保留所有参数，例如反序列化忽略多余字段时也会拒绝。
- [审批适配器](../../crates/toma-runtime/src/instance/resumable/approval.rs)复用 WriteRun 的申请与审批流程。内部 RunState 连同父状态在同一个 LoopStore 事务保存。独立 RunStore 无法通过相同 RunKey 取出这份申请。操作失败或回执丢失时重读父记录，禁止向独立通道补交同一申请。
- WaitingWrite 占据下一个工具位置，steps 只计已提交动作。每次提交、决定、撤回各增加一个父修订号。子修订号从 1 起算。首次等待期间父修订号等于 1 加两倍已提交步数再加子修订号。后续写入叠加已归档的修订增量。判断阶段要读取 phase，不能依赖奇偶性。每次决定重新绑定当前权限并比较完整父快照，竞争失败返回 Conflict。
- 业务截止时间不能晚于父截止时间。超时不会主动唤醒。拒绝及撤回不会自动改用新参数重试。父状态为 WaitingWrite 时，普通 advance_loop 和 read_loop_output 一律拒绝。

### 执行或核对写入

`loop_approval` 重新绑定完整快照后，宿主依据 `pending_write()` 的子阶段决定是否调用 `resume`。审批决定本身不触发外部调用。下表中的修订号以首个模型请求即提出写入为例。

| 子阶段 | 父修订号 | 允许的行为 |
| --- | --- | --- |
| WaitingApproval | 4 | 审核或撤回，无业务写入 |
| Approved | 5 | 未过期时原子争用写入资格，或在领取前撤回 |
| Reconciling | 6 | 仅收到正确预留回执的获胜者可以发出首次写入。其他调用只能查凭证 |
| Completed | 7 | 凭证仅留在写入子记录，不能重复执行 |
| Rejected、Cancelled、Expired | 随决定变化 | 禁止分派或伪造凭证 |

提交资格前和返回后均检查当前模板授权、策略、工具版本、业务权限、时限和取消。提交使用完整快照比较，获胜者还会核对返回的整份记录与预期后继是否相同。提交凭证必须匹配该次预留。外部业务系统须自行鉴权，按 operation_id 去重并提供可信查询。存储事务不跨越外部 I/O。

进程中断、工具错误、回执无法确认时先重读父记录。Reconciling 即使没有凭证也不允许重发。业务截止时间过后只允许在父运行仍有效且鉴权通过时核对已领取的操作。父运行过期后保留证据，改由宿主线下查证，不自动延期。已提交的凭证不会直接发送给模型。

若开启审计，缺少当前映射会在预留和查询前拒绝。WriteRequested 和 WriteLookupRequested 仅表示请求进入检查，Ended(Paused) 表示循环仍挂起。事件不包含参数、凭证和操作 ID。宿主从子记录的 changes_since 读取实际阶段变化，详见[接入步骤](../guides/README.md)、[审批竞争测试](../../integrations/storage/sqlite/tests/loops/approval.rs)与[进程退出测试](../../integrations/storage/sqlite/tests/loops/approval/dispatch.rs)。

### 将获准的状态关联到模型调用

`LoopApproval::share_status` 在绑定当前权限后，向受信宿主提供 RunKey、写入子记录和拟披露的 JSON 值。宿主只能同意或拒绝。结果对象只有 status 字段，取值为 completed、rejected、cancelled 或 expired。WaitingApproval、Approved 和 Reconciling 不能生成结果。未获得同意时保持 WaitingWrite。

同意后在同一事务归档审批记录、写入原调用 ID 的 ToolResult 并改为 Ready。历史不追加凭证、审批主体、宿主操作 ID 或其他业务数据。原输入和模型自己提出的参数仍在历史中。宿主决定披露前须考虑后续请求的上下文。提交后的状态会成为该运行后续模型请求的输入，不能靠取消当前读取撤销。下一步另行调用 advance_loop，仍检查当前模板权限、模型调用策略、步数、时限和预算。

- 该操作只计一个工具步骤，归档和回传同时完成，父修订号增加 1。若一个已归档操作有 N 条子变更，父修订号比普通工具多 N 减 1。后续应使用接口返回的修订号。
- `settled_writes()` 按工具步骤返回受信宿主可查的子记录。同一任务运行中，相同工具不得再次申请同一宿主操作 ID。跨运行的幂等性继续由业务系统保障。
- 并发回传只有一次成功。若回执丢失，重读原键。已经 Ready 时无需再次审批或写入。某个后续普通动作中断并经人工核对终结时，按最小保留规则清除历史和写入归档，仅保留核对信息与修订偏移。审计留存由宿主另行处理。

[离线示例](../../examples/approved-loop/README.md)与[状态回传测试](../../integrations/storage/sqlite/tests/loops/approval/share.rs)覆盖获准和拒绝路径。运行事件 WriteStatusRequested 仅记录申请，不带状态对象或业务数据。

## 只读恢复最终交付

`read_loop_output` 接收原 RunKey 和确切修订号，只对 Completed 生效。恢复和推进共用模板装配、授权及截止时间检查。即使剩余步骤为零，也可以在原有效期内读取。接口不调用动作分派、不占用新步骤、不修改存储或模型额度。

1. 重新检查最后一条模型候选值的 Complete 策略。按当前结构化输出契约从原始候选值重新解码和校验，结果必须和已保存的最终值相同。例如 JSON 字符串解码后的普通文本可能无法再次当作 JSON 解析。
2. 检查规范化结果的策略。首次交付和恢复读取都会在即将返回前复查授权、取消和时限，并对不同的原始值与规范化结果分别检查策略。终态不因拒绝交付而改变。
3. 每次恢复校验分配独立的进程内 Run ID，步骤号沿用已完成步骤。成功绑定审计上下文后依次记录 Started、OutputRecoveryRequested、Ended。读取事件没有回答、参数或业务键。新增事件需在穷尽匹配 EventKind 和 AuditKind 时处理。Ended 仅描述校验过程，观察器仍可在最后一刻撤权，调用方必须检查返回值。

多方并发读取可能都成功。存储端的动作独占不能保证下游只收到一次，交付方需用稳定业务键去重。详见[恢复读取测试](../../integrations/storage/sqlite/tests/loops/output.rs)。

## 中断处理与存储边界

- 发生 Conflict 时重新读取。其他调用者可能已经完成该动作，不要把新修订号代回旧请求。
- 领取后出现取消、存储超时、回执丢失、动作失败或进程死亡，都可能留下 InFlight。旧请求是否到达外部系统不能靠此状态判定。通过 next_action 识别待核对的那一步，交由宿主查证。禁止重领、改库回退或用新 ID 自动重试。
- 整个快照限 1 MiB，包含明文业务指令、用户输入、模型回复、工具参数与结果。限制宿主目录、数据库、日志和备份访问。低层 LoopStore 只面向受信宿主。结构与版本检查不能抵御有写权限的恶意改库或备份回滚。超限、无法无损编码或读取异常时拒绝提交或继续执行。
- 旧执行者停止且外部凭据核对完毕后，宿主可调用 close_interrupted_loop。必须由同租户审核人确认原 RunKey、模板、确切快照和证据引用。事务再次比较完整快照，结果先提交时旧核对失败，核对先提交时迟到结果失败。Interrupted 记录原领取修订号、尝试的步骤与动作类别、审核主体、核对时间和证据引用，不返回业务结果。参见[核对测试](../../integrations/storage/sqlite/tests/loops/review.rs)。
- [存储与重启测试](../../integrations/storage/sqlite/tests/loops.rs)验证进程退出、并发领取、撤权和预算。[边界测试](../../integrations/storage/sqlite/tests/loops/boundaries.rs)验证审批、沙盒绑定、超时与输出验收。[示例](../../examples/resumable-loop/README.md)可在本地复现。
