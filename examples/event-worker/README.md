# 订单事件唤醒

运行 `cargo run --locked -p toma-storage-sqlite --example event-worker`。使用临时 SQLite 文件和 Echo，先检查启动时的待处理记录，再等待订单更新。宿主驱动收件与消费两个 Future。最后一个收件句柄释放后，消费者处理完已触发的扫描并退出。

```text
processed=1 status=Completed revision=4
```

[程序](main.rs)先验证生产者拿到 Queued，再独立从数据库检查处理结果。创建、收件、领取与休眠分别对应修订号 1 至 4。本例在进程内传递无正文的信号。分进程运行时可选用[本机 FIFO 适配器](../../integrations/communication/local/README.md)。没有常驻线程、轮询或网络请求。参见[接入指南](../../docs/guides/README.md)和[中断与重启测试](../../integrations/storage/sqlite/tests/instances/worker.rs)。
