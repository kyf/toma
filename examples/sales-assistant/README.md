# 销售助手 · 经审批创建跟进单

从仓库根目录执行以下命令。需要 Rust 与 C 编译器。示例使用临时目录里的两份 SQLite 文件，执行完毕后回收。不会使用真实 CRM、网络或模型账号。

```bash
cargo run --locked -p toma-storage-sqlite --example sales-assistant
cargo test --locked -p toma-storage-sqlite --test recovery
```

[组装代码](main.rs)创建客户 7 的跟进申请，模拟已认证主管审核，关闭存储并重新打开，然后对同一运行恢复两次。预期输出如下。

```text
WaitingApproval
Completed order-1
Completed order-1
```

[示例 CRM](crm.rs)仅授权 demo 租户下的 sales 为客户 7 和 8 创建跟进单，业务表用唯一操作键去重。同一键换客户会返回冲突。真实系统必须读取实际归属、校验业务版本、记录审批凭证并保护数据库，不能直接沿用固定身份判断。

[进程恢复测试](../../integrations/storage/sqlite/tests/recovery.rs)让子进程分别在以下位置退出，父进程重开检查点和业务库，逐次核对实际订单数。

| 退出位置 | 恢复后的行为 | 三次恢复后订单数 |
| --- | --- | --- |
| 已审批，尚未预留写入 | 竞争写入资格，获胜者创建 | 1 |
| 已预留，业务写入尚未发出 | 只查凭证，仍不确定时保持 Reconciling | 0 |
| 业务库已提交，运行时未保存凭证 | 查询原单并保存回执 | 1 |

[HTTP 恢复示例](../http-write-recovery/README.md)复用这份 CRM，并在可挂载的 Server 入口验证相同的三个中断位置。示例验证单次写入和恢复。客户筛选、模型生成建议、真实人工审批界面和完整多步骤销售工作流尚未接入。参见[写入状态机](../../docs/architecture/write-runs.md)。
