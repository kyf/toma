# 从 SQLite 唤醒长期实例

执行 `cargo run --locked -p toma-storage-sqlite --example sleeping-instance`。示例使用临时数据库和 Echo。每轮重新创建 Runtime、模板池和数据库连接，不调用外部服务。

```text
"first" Sleeping pairs=1 steps=4
"second" Sleeping pairs=2 steps=2
```

[示例](main.rs)只传递稳定的实例键和上一次休眠修订号。第二轮从磁盘恢复第一轮问答，沿用原有到期时间和剩余步骤。参见[接入指南](../../docs/guides/README.md)及[后端测试](../../integrations/storage/sqlite/tests/instances.rs)。当前在轮次之间恢复，不会自动重放运行中断时未确认的操作。
