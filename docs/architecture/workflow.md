# 固定工作流的动作检查点

## 如何接入

用 `AgentTemplate::with_workflow` 显式绑定经宿主审核的计划，按版本 `pin` 到存储。宿主从认证上下文构造 RunKey，包含租户、主体、会话、实例、任务和本次运行的标识。重启后重新装配运行时，用 `restore_workflow` 核对计划、声明、子模板和当前授权。参见[可运行工单示例](../../examples/resumable-workflow/main.rs)。

- `InstancePool::create_workflow` 只创建单次输入的 Ready 记录。重复创建返回 Conflict。普通 run、Session 和长期实例 wake 不会自动生成动作检查点。
- 首次持久化计划前检查全部动态工具绑定，包含向模型隐藏的定义。后续模型节点不提供工具说明，不受暂时失效的工具阻塞。领取工具节点前只校验目标绑定。此时拒绝会保留原修订号，宿主可重新绑定匹配的定义后继续。领取成功后才发现撤权时仍按中断规则核对。见[检查点回归测试](../../integrations/storage/sqlite/tests/checkpoint_bindings.rs)。
- `advance_workflow` 接收上次确认的修订号。模型、工具、最终验收各占一个步骤，布尔分支只决定路径。每条路径最多经过一个模型节点。模型只返回值，不能指定动作。工具调用由计划生成，请求及同一调用编号的结果一次提交。与[默认 ToolLoop](tool-loop.md)分别保存，不能混用。
- 返回的 WorkflowReport 包含本次片段的运行编号、事件、阶段和已提交进度。中间动作的 output 为 None，成功的 JSON 空值为 Some(Value::Null)。事件早于检查点提交产生，不能凭 ToolFinished 或 Ended 确认提交。
- 宿主负责校验普通工具的只读语义和数据访问权限。写工具只通过显式 Write 节点提案和独立的审批入口分派。

## 重启或回执丢失

先按原键调用 `load_workflow`，读取实际状态。不要换键重发。

| 状态 | 可执行的操作 |
| --- | --- |
| Ready | 查看 next_action。Write 只能通过 workflow_approval 提交，其他动作使用 advance_workflow。旧修订号返回 Conflict |
| WaitingWrite | 根据 pending_write 的子阶段审核、撤回、执行、查凭证或回传状态。禁止普通推进 |
| InFlight | 等待在途工作者完成，或停止工作者并核对外部记录。不能重新领取 |
| WaitingApproval | 取得当前审核人的明确决定后调用 `review_workflow_output`。不能继续执行或读取最终结果 |
| Rejected | 拒绝交付的终态，不接受新决定或后续动作 |
| Completed | 使用 `read_workflow_output` 恢复交付。不会消耗步骤或再调用模型、工具 |
| Interrupted | 只保留核对结论，拒绝后续执行和迟到的提交 |

[存储转换](../../crates/toma-storage/src/workflow.rs)在同一个锁或事务内比较完整旧快照。创建修订号为 1，每次领取和提交各增加 1。两个连接竞争同一动作时，只有收到与预期完全相同的领取回执的一方可以分派。模型和工具运行时不持有数据库事务。领取之后发生断电、取消、执行失败或结果超限，都可能留下 InFlight。无法由这个状态判断外部动作是否已执行。超时不会释放执行权。

宿主确认原工作者停止、外部影响和额度预留已核对后，可以调用 `close_interrupted_workflow`。传入原快照、同租户审核人和最长 256 字节的证据引用。当前模板和原始计划必须一致。宿主回调检查审核资格和证据。终结会保留领取位置与核对信息，移除当前记录中的输入、历史和运行绑定。终结不会回滚外部操作或退款，备份和日志仍需独立治理。

## 业务写入审批

`WorkflowStep::Write { name, version, input }` 显式指定名称、版本和参数来源。固定参数必须是 JSON 对象，Previous 在执行时也必须产生对象。模板的 write_tool 声明须覆盖所有分支，动作检查点还会拒绝流程未引用的写权限。带写入节点的计划要求持久检查点，普通 run 和 Session 在分派前拒绝。实现见[写入适配器](../../crates/toma-runtime/src/instance/resumable/approval.rs)和[销售示例](../../examples/write-workflow/README.md)。

每次操作都先按原键读取完整快照，使用 `workflow_approval` 将当前运行、快照和强类型 WriteTool 绑定一次。与 [ToolLoop 写入](tool-loop.md)复用 WriteRun 的审核、独占执行和查证逻辑。工作流和审批子记录在同一事务内提交。独立 RunStore 无法取出子记录。

| 位置 | 入口 | 结果 |
| --- | --- | --- |
| Ready 且下一步为 Write | submit | 严格核对计划参数、工具版本、宿主操作编号和时限，进入 WaitingWrite |
| WaitingApproval 子阶段 | decide 或 withdraw | 审核通过、拒绝、到期或撤回。此处不调用业务系统 |
| Approved | resume 或 withdraw | 先原子转到 Reconciling，只有获得准确提交回执的一方可首次写入。领取前可撤回 |
| Reconciling | resume | 只读查询已有凭证。查不到时继续保留，不重新写入 |
| Completed、Rejected、Cancelled、Expired 子阶段 | share_status | 宿主明确授权后归档该写入，在下一步从 Ready 继续 |

- 每次子记录转换和状态回传各增加一个父修订号。只在状态回传时计一个工作流步骤。新实例池只能收紧步骤上限和期限。审批等待占用总期限，过期不自动核销。外部服务须独立执行幂等检查。无法确认时保留原键核对。
- 策略会检查 RequestWrite 提案、以流程调用编号标识的 CallTool 和以业务操作编号标识的 CallTool。宿主按当前作用域核对工具权限与审核人资格。多个写节点不能在同一流程中重复使用同一工具和操作编号。
- 回传只生成 `{"completed":true,"status":"completed"}` 或对应的失败终态。可用 completed 选择后续分支。调用记录保留工具名称与流程编号，参数用空对象替代。凭证、审核人、业务操作编号和写入参数留在私有记录。之前的用户消息和工具结果仍可能含相同数据，宿主应独立审核模型可见的历史。
- 宿主通过 `settled_writes()` 查看已归档的私有凭证。后续动作中断并经核对终结时会删除当前快照的历史和写入明细，应事先保存必要业务凭证。终结和最终交付审批都不能撤销写入。
- [专项测试](../../integrations/storage/sqlite/tests/workflows/writes.rs)覆盖身份、版本、策略、参数、撤回、分支及多次操作。[中断测试](../../integrations/storage/sqlite/tests/workflows/writes/recovery.rs)覆盖双连接竞争、领取后撤权、回执丢失和进程退出。

## 交付前的人工审批

将 `WorkflowStep::Approval` 放在最外层最后，所有分支汇合后共用这一个审批点。它计入计划的 128 个节点上限。审批必须有前置动作，不能单独出现、重复、嵌套或放在中途。添加或移除时使用新模板版本。普通运行和会话入口缺少持久检查点，会在执行模型或工具之前拒绝该计划。

1. 最后一个 Complete 动作执行输出契约和策略校验，成功后持久化候选值并进入 WaitingApproval。该片段发送 Ended(Paused)，报告的 output 和 next_action 都为空。读取 phase 区分等待审批和已经结束。终态审批与拒绝均不再消耗执行步数。
2. 宿主保存审核所依据的完整快照，认证审核人并核对其查看候选的权限。底层 `pending_output()` 和历史仅供可信宿主使用。决策回调接收审核人、运行键和已验证的候选值，不得用模型输出决定是否批准。审核人必须同租户，岗位、数据范围、是否要求复核人与申请人不同由宿主判断。
3. `review_workflow_output` 重新绑定快照和计划，验证原始候选及其转换结果，要求与存储值相同。回调执行后再检查撤权、取消和期限。未授权返回 Denied，保留原状态。明确批准或拒绝只允许原快照成功更新一次。并发时多个回调可能运行，回调不要执行外部写入。OutputReviewRequested 审计事件只记录请求，实际决定以持久记录为准。
4. 批准进入 Completed，拒绝进入 Rejected。决定使修订号增加 1，保留审核人、决定、时间和所审修订号。拒绝会移除单独保存的候选值，私有历史仍可能包含原文。批准接口只返回修订号，交付需再调用 `read_workflow_output` 复核当前策略、期限与契约。

等待计入总期限。Agent 默认期限 30 秒，有人工参与时应按流程时长同时配置模板和实例池。到期后拒绝审核和读取，不会自动批准、拒绝或重新发起。参见[教师审核示例](../../examples/reviewed-workflow/README.md)和[专项测试](../../integrations/storage/sqlite/tests/workflows/approval.rs)。这项审批仅控制最终结果交付，不授权业务写入。

## 权限与预算

[Runtime](../../crates/toma-runtime/src/instance/resumable/workflow.rs)按受信计划重新推导下一动作，校验已走过的分支、工具名、参数及结果关联。不会再次执行历史节点。恢复时比较模板、展开后的指令、工具 Schema、计量配置、审计开关与策略数量。别名相同不能证明实现相同，宿主需固定适配器和回调版本。隔离工具必须重新绑定沙盒。业务输出只在验权后交付，重读时还会对原始候选值重新执行输出契约并比对已保存结果。

池与模板取更紧的步骤上限和截止时间，成功领取时持久化收紧值。等待和停机时间都计入期限。用完步骤仍可在有效期内验权读取已完成结果。启用模型计量时使用 `stored_model_meter`。宿主需提供跨重启稳定的账户和动作预留号。按原输入估值、费率和输出上限核对余额。[账户预留](../../examples/model-budget/README.md)与动作提交使用各自的事务，需分别核对。

内存和 SQLite 均限制单条编码记录为 1 MiB，包含原始输入、模板绑定、参数、输出和历史。宿主需要为后续增长留出空间，保护存储、日志和备份。结构校验不能防止具有数据库写权限的一方同步伪造所有字段或回滚备份。

运行 `cargo test --locked -p toma-storage-sqlite --test workflows` 验证[共同契约](../../integrations/storage/sqlite/tests/workflows.rs)、[进程退出与撤权](../../integrations/storage/sqlite/tests/workflows/recovery.rs)及[预算、隔离与记录完整性](../../integrations/storage/sqlite/tests/workflows/integrity.rs)。
