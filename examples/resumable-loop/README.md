# 从已保存的工具请求继续执行

在仓库根目录运行 `cargo run --locked -p toma-storage-sqlite --example resumable-loop`。示例使用本地模型、强类型 Rust 工具和临时 SQLite 文件，不需要服务或密钥。

```text
pending tool at revision 3
steps=4 revision=9 result="resolved"
```

[程序](main.rs)在首个模型请求提交后释放连接、实例池和 Runtime，随后从新的连接读取同一条工单任务。模型已选中查询工具，重开后直接按原参数查询，再让模型读取真实工具返回值。最后一步故意丢弃返回值。第三次打开数据库后调用 read_loop_output，在四步额度全部用完时按原修订号取回结果。

| 已确认的修订号 | 已完成的工作 | 下一步 |
| --- | --- | --- |
| 1 | 固定输入、模板和预算 | 请求模型 |
| 3 | 模型返回调用 ID 和参数 | 执行查询 |
| 5 | 保存匹配该 ID 的工具结果 | 模型生成回答 |
| 7 | 保存待校验的回答 | 验收输出 |
| 9 | 保存最终结果 | 按需重新校验和读取 |

本例不包含写入审批。请用 phase 判断执行状态，遇到 InFlight 先核对外部执行凭据。程序不会根据超时或进程重启自动重发。宿主查明执行状态并隔离旧执行者后，可按[核对流程](../../docs/guides/README.md)终结该次运行。示例中的临时目录只在程序生命周期内存在，[进程退出测试](../../integrations/storage/sqlite/tests/loops.rs)另用父进程保留目录，在子进程退出后核对四个边界，包括最终提交后、API 返回前退出。

参见[检查点协议](../../docs/architecture/tool-loop.md)和[接入指南](../../docs/guides/README.md)。
