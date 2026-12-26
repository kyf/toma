# 固定工作流的动作检查点

## 如何接入

用 `AgentTemplate::with_workflow` 显式绑定经宿主审核的计划，按版本 `pin` 到存储。宿主从认证上下文构造 RunKey，包含租户、主体、会话、实例、任务和本次运行的标识。重启后重新装配运行时，用 `restore_workflow` 核对计划、声明、子模板和当前授权。参见[可运行工单示例](../../examples/resumable-workflow/main.rs)。

- `InstancePool::create_workflow` 只创建单次输入的 Ready 记录。重复创建返回 Conflict。普通 run、Session 和长期实例 wake 不会自动生成动作检查点。
- `advance_workflow` 接收上次确认的修订号。模型、工具、最终验收各占一个步骤，布尔分支只决定路径。每条路径最多经过一个模型节点。模型只返回值，不能指定动作。工具调用由计划生成，请求及同一调用编号的结果一次提交。与[默认 ToolLoop](tool-loop.md)分别保存，不能混用。
- 返回的 LoopReport 包含本次片段的运行编号、事件和已提交进度。中间动作的 output 为 None，成功的 JSON 空值为 Some(Value::Null)。事件早于检查点提交产生，不能凭 ToolFinished 或 Ended 确认提交。
- 宿主负责校验工具的只读语义和数据访问权限。检查点拒绝声明写工具的模板。需要审批写入时使用[已支持审批的 ToolLoop](../../examples/approved-loop/README.md)。不能把写操作伪装成普通工具。

## 重启或回执丢失

先按原键调用 `load_workflow`，读取实际状态。不要换键重发。

| 状态 | 可执行的操作 |
| --- | --- |
| Ready | 当前宿主重新验权并领取下一动作。过期修订号返回 Conflict |
| InFlight | 等待在途工作者完成，或停止工作者并核对外部记录。不能重新领取 |
| Completed | 使用 `read_workflow_output` 恢复交付。不会消耗步骤或再调用模型、工具 |
| Interrupted | 只保留核对结论，拒绝后续执行和迟到的提交 |

[存储转换](../../crates/toma-storage/src/workflow.rs)在同一个锁或事务内比较完整旧快照。创建修订号为 1，每次领取和提交各增加 1。两个连接竞争同一动作时，只有收到与预期完全相同的领取回执的一方可以分派。模型和工具运行时不持有数据库事务。领取之后发生断电、取消、执行失败或结果超限，都可能留下 InFlight。无法由这个状态判断外部动作是否已执行。超时不会释放执行权。

宿主确认原工作者停止、外部影响和额度预留已核对后，可以调用 `close_interrupted_workflow`。传入原快照、同租户审核人和最长 256 字节的证据引用。当前模板和原始计划必须一致。宿主回调检查审核资格和证据。终结会保留领取位置与核对信息，移除当前记录中的输入、历史和运行绑定。终结不会回滚外部操作或退款，备份和日志仍需独立治理。

## 权限与预算

[Runtime](../../crates/toma-runtime/src/instance/resumable/workflow.rs)按受信计划重新推导下一动作，校验已走过的分支、工具名、参数及结果关联。不会再次执行历史节点。恢复时比较模板、展开后的指令、工具 Schema、计量配置、审计开关与策略数量。别名相同不能证明实现相同，宿主需固定适配器和回调版本。隔离工具必须重新绑定沙盒。业务输出只在验权后交付，重读时还会对原始候选值重新执行输出契约并比对已保存结果。

池与模板取更紧的步骤上限和截止时间，成功领取时持久化收紧值。等待和停机时间都计入期限。用完步骤仍可在有效期内验权读取已完成结果。启用模型计量时使用 `stored_model_meter`。宿主需提供跨重启稳定的账户和动作预留号。按原输入估值、费率和输出上限核对余额。[账户预留](../../examples/model-budget/README.md)与动作提交使用各自的事务，需分别核对。

内存和 SQLite 均限制单条编码记录为 1 MiB，包含原始输入、模板绑定、参数、输出和历史。宿主需要为后续增长留出空间，保护存储、日志和备份。结构校验不能防止具有数据库写权限的一方同步伪造所有字段或回滚备份。

运行 `cargo test --locked -p toma-storage-sqlite --test workflows` 验证[共同契约](../../integrations/storage/sqlite/tests/workflows.rs)、[进程退出与撤权](../../integrations/storage/sqlite/tests/workflows/recovery.rs)及[预算、隔离与记录完整性](../../integrations/storage/sqlite/tests/workflows/integrity.rs)。
