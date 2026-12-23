# 从 SQLite 唤醒长期实例

执行 `cargo run --locked -p toma-storage-sqlite --example sleeping-instance`。示例使用临时数据库和 Echo。每轮重新创建 Runtime、模板池和数据库连接，不调用外部服务。

```text
"first" Sleeping pairs=1 steps=4
"second" Sleeping pairs=2 steps=2
```

[示例](main.rs)第一轮用 wake 直接执行，再用 enqueue_event 保存第二条输入并释放连接。第二轮只保留已认证的 Scope，通过 queued_events 分页找回实例键、事件 ID 和修订号，再用 deliver_event 从磁盘读取正文并执行。程序检查 Completed，沿用原有问答、到期时间和剩余步骤。参见[接入指南](../../docs/guides/README.md)及[并发与中断测试](../../integrations/storage/sqlite/tests/instances/inbox.rs)。当前在轮次之间恢复，不会自动重放运行中断时未确认的操作。
