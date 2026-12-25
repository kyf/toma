# 脱敏审计归档与到期清理

运行 `cargo run --locked -p toma-storage-sqlite --example audit-archive`。示例使用临时 SQLite 文件、Echo 和模拟的宿主时钟，不需要凭证。

```text
complete=true expired=true remaining=0
```

[示例程序](main.rs)为单次运行绑定一组数字代号。同步回调用 try_send 写入有界队列，独立的异步消费者按顺序提交。队列满或断开会标记本次采集不完整。运行结束并关闭发送端后，宿主等待消费者排空、重开文件，检查事件数与最后的 Completed，再测试提前清理被拒绝、到期后清理成功。

示例的固定代号和期限仅适用于临时库。持久运行时要为每个进程生命周期分配唯一的 producer，按实际授权记录原始映射和保留期限。队列中的事件可能随进程退出丢失。若审计是执行前提，宿主需另行提供可靠收集机制。参见[接入指南](../../docs/guides/README.md)第 30 节和[损坏与并发测试](../../integrations/storage/sqlite/tests/audit.rs)。
