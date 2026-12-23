# 按批处理工单事件

执行 `cargo run --locked -p toma-storage-sqlite --example event-batch`。程序在临时 SQLite 中保存三个工单实例，关闭连接后再发现和投递事件。每页检查两个实例，最多并发两次。第二个工单由离线模型返回错误。另两个工单正常完成。

```text
pages=2 completed=2 failed=1 queued=0
```

[示例](main.rs)使用固定数据，遇到存储或权限错误会退出。业务应用应逐项检查 result 和 run_result，遇到冲突或提交结果不明时按原事件 ID 查证。中断与失败均不自动重试。示例在处理完两页后结束，没有常驻消费者。参见[接入指南](../../docs/guides/README.md)和[并发测试](../../integrations/storage/sqlite/tests/instances/batch.rs)。
