# 固定工作流审批后创建跟进单

运行 `cargo run --locked -p toma-storage-sqlite --example write-workflow`。示例使用两个临时 SQLite 文件，分别保存工作流与模拟 CRM 的跟进单。审批决定由离线样本提供。流程不访问外部服务。

```text
Approved
steps=2 status="completed"
```

[示例源码](main.rs)固定了写工具名称、版本和客户编号。宿主提交申请，主管核对内容并批准。此时尚未创建跟进单。重开数据库后，应用重新核对模板和权限，用 `resume` 执行一次写入，再通过 `share_status` 回传固定状态。写节点与最终输出校验各占一步。

实际应用需要从已认证身份取得操作人和审核人，按业务权限核对整份提案。为同一业务动作固定操作编号，不能把它换成每次启动时的运行序号。业务端负责幂等和可复查的凭证。遇到 Reconciling 只查凭证，不能换一个编号重新创建。

[写入协议](../../docs/architecture/workflow.md)说明恢复与回传边界。对外交付还需审核时，可以在最外层末尾再加一个[交付审批节点](../reviewed-workflow/README.md)。拒绝交付不会撤销已经创建的跟进单。
