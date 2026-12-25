# 重启后拒绝重复的模型请求

```bash
cargo run --locked -p toma-storage-sqlite --example model-budget
```

[示例](main.rs)用临时 SQLite 数据库和离线模型处理工单分类。宿主先分配 14 个 Token 和 52 个费用单位。每次输入固定估为 3，输出上限为 4。按输入单价 2、输出单价 5 预留 7 个 Token 和 26 个费用单位。固定估值仅用于这个离线样本。

| 操作 | 结果 | 剩余 Token | 剩余费用单位 |
| --- | --- | --- | --- |
| 处理工单 7 的版本 1 | 预留并调用 | 7 | 26 |
| 重开数据库，再次提交相同操作 | Conflict | 7 | 26 |
| 处理工单 8 的版本 1 | 预留并调用 | 0 | 0 |
| 处理工单 9 的版本 1 | BudgetExceeded | 0 | 0 |

终端应输出 `reserved=2 tokens_left=0 cost_left=0`。预留 ID 使用宿主分配的业务操作标识和步骤号。示例中每个操作固定只有一次模型请求，因此重试时能直接还原原 ID。通用多步任务应在调用前保存与具体动作绑定的 ID。策略或步骤可能变化时，单凭当前步骤号无法匹配旧动作。

进程退出后如何判断某次请求的结果，请参考[接入指南](../../docs/guides/README.md)和[真实子进程退出测试](../../integrations/storage/sqlite/tests/budgets.rs)。预留记录只能证明额度已扣减，不能证明提供者收到请求、生成结果或实际扣费。

## 核对第一笔预留

随后示例用离线数据模拟宿主确认的用量。工单 7 实际输入 4、输出 4，合计 8 个 Token，按原费率计算为 28 个费用单位。与预留相比多出 1 个 Token 和 2 个费用单位。两项余额均已用完，重复提交同一条核对后重开数据库，第二行应输出 `actual_tokens=8 actual_cost=28 overdrawn=true`。

此状态禁止新预留。已经产生的调用继续保留原操作 ID。示例没有连接供应商或处理真实账单。见[八项离线核对测试](../../integrations/storage/sqlite/tests/budgets/usage.rs)。
