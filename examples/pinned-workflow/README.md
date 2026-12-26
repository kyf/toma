# 重开 SQLite 后按固定流程处理工单

执行 `cargo run --locked -p toma-storage-sqlite --example pinned-workflow`，预期输出如下。

```text
"verified ticket-7" steps=3 remaining=0
```

[示例](main.rs)先用 `AgentTemplate::with_workflow` 绑定一份已验证的流程，调用 `pin` 保存模板，再让实例休眠并将工单入队。第一组运行时与数据库连接离开作用域后，程序重开 SQLite，重新建立模型、工具、授权函数和实例池。处理已排队事件时，Echo 提供工单号，必经的 verify 工具核对编号，Runtime 检查并交付结果。这三个动作耗尽原实例的剩余步骤。

## 如何安全恢复模板

1. 由受信宿主选择模板名称、版本、完整流程与注册的工具。绑定时核对全部分支中的工具白名单。需要审批的写入不能作为普通工具节点。
2. 使用 `restore_workflow` 传入同一份 Rust 流程。Runtime 比较整份模板的字节，包含固定参数、条件、两个分支、顺序和子模板清单。数据库中的流程不会被反序列化为可执行策略。修改任一分支都应提升模板版本。
3. 宿主核对恢复的 AgentDefinition 和直接子模板清单，并传入当前授权。只将通过验收的模板注册到实例池。宿主还要固定模型和工具别名所绑定的实现，避免同一别名指向不同业务行为。

默认 ToolLoop 使用格式 1，固定 Workflow 使用格式 2，二者的恢复入口不能互换。普通 `strategy(...)` 仍用于内存执行。固定参数会原样持久化，禁止写入密钥或客户数据。

本例恢复了轮次间的实例与待处理事件。需要在单次输入的动作之间暂停，使用[只读固定流程的动作检查点](../resumable-workflow/README.md)。本例的事件唤醒不会自动开启它，若运行中断，遵循原有的[长期实例处理约定](../sleeping-instance/README.md)。[模板专项测试](../../integrations/storage/sqlite/tests/templates/workflow.rs)覆盖重新授权、版本冲突、损坏记录和混用拒绝。
