# SqliteStore

`toma_storage_sqlite::SqliteStore::open(path).await?` 打开宿主选择的专用本地文件并建立 toma_write_runs_v1 和 toma_instances_v1 两张表。建议单独使用受限目录，保护主库、日志和备份。库内保存原始操作参数与审批身份，当前不提供透明加密或自动过期。禁止保存凭证、使用模型指定的路径或将数据文件提交到仓库。

每份检查点是一行记录，含私有状态与可重建事件。通过 BEGIN IMMEDIATE 事务串行完成读取、预期修订号核对、状态转换与写回。共享连接的等待使用异步锁，文件操作在阻塞线程执行，独立连接的数据库忙等待上限为三秒。持久化调用中断时后台事务仍可能提交，必须重读再决定下一步。读取到错误格式、越界数据或不合法状态序列时直接失败。

运行 `cargo test --locked -p toma-storage-sqlite` 复现[共同契约和重开测试](tests/contract.rs)。适配器使用 rusqlite 的 bundled 特性，需要 C 编译器。参见[写入快照格式](../../../docs/architecture/write-runs.md)和[长期实例接入指南](../../../docs/guides/README.md)。长期实例将完整成功问答保存在本地，单个快照上限 1 MiB。宿主应限制数据保留期限并保护文件访问。
