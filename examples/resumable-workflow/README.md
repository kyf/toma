# 在固定流程的两个动作之间重启

从仓库根目录运行以下命令。示例只使用本地 Echo、只读校验工具和临时 SQLite 文件。

```bash
cargo run --locked -p toma-storage-sqlite --example resumable-workflow
```

预期输出为 `resumed=3 steps=3 revision=7 answer="verified ticket-7"`。

[示例代码](main.rs)在模型返回工单号后释放实例池、运行时和数据库连接。第二个实例池重新验收模板，从数据库读取进度，执行剩余动作。各修订号由存储返回，应用不用自行计算。

| 位置 | 已确认步数 | 修订号 | 下一步 |
| --- | --- | --- | --- |
| 保存输入 | 0 | 1 | 调用模型 |
| 模型回复已提交，此时关闭连接 | 1 | 3 | 校验工单 |
| 只读工具的调用与结果已一同提交 | 2 | 5 | 验收最终输出 |
| 验收结果已提交 | 3 | 7 | 可以重新验权后读取结果 |

`advance_workflow` 每次只执行一个动作。宿主收到错误后，先读 `WorkflowStore::load_workflow`。只有 Ready 可以推进。InFlight 表示已领取但结果未确认，必须停止自动分派。配置[交付审批](../reviewed-workflow/README.md)的流程在 WaitingApproval 时需等待决定，Rejected 终态不能交付。Completed 时用 `read_workflow_output` 再次检查权限和契约。不要直接向业务调用者暴露快照。

[恢复协议](../../docs/architecture/workflow.md)说明权限变化和中断核对。示例在同一进程重建宿主。[子进程测试](../../integrations/storage/sqlite/tests/workflows/recovery.rs)另行验证进程真正退出的四个位置。
