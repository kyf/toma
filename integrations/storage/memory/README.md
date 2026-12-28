# MemoryStore

`toma_storage_memory::MemoryStore::default()` 提供单进程的 RunStore、InstanceStore、OutboxStore、BudgetStore、LoopStore、TemplateStore 和 FactStore。克隆实例共用同一份映射和版本检查，新建实例没有旧数据。进程结束即失去检查点，不适合作为真实业务写入的恢复依据。没有自动过期或容量淘汰，宿主需要限制任务数量。

[存储契约](../../../docs/architecture/write-runs.md)和[跨后端公共用例](../../../tests/compatibility/run_store.rs)适用于内存与 SQLite。运行 `cargo test --locked -p toma-storage-memory --test contract` 即可独立检查内存适配器。

[发件箱](../../../examples/event-outbox/README.md)按先实例后发件的顺序加锁。写入前校验两份记录的编码与容量，失败时不改变任一映射。授权回调在锁内复核，不得重入存储。重投已结算的事件会复核权限和入队记录，直接返回原回执，保留原映射。运行 `cargo test --locked -p toma-storage-memory --test mailbox` 验证[共同收发契约](../../../tests/compatibility/README.md)。

InstanceIndex 使用 BTreeMap 对编码后的实例键做范围查询，顺序与 SQLite 一致。分页只复制本页的键和至多一个后续键，释放锁后再逐条读取快照。跨页查询期间可能收到新事件。参见[实例发现契约](../../../tests/compatibility/discovery.rs)。

[模型账户](../sqlite/tests/budgets.rs)按作用域与账户 ID 分开，余额和预留明细在同一锁内提交，受与 SQLite 相同的条数和字节上限约束。[模板](../sqlite/tests/templates.rs)在一份宿主目录内按名称、版本固定。相同内容可重复登记，其他更改返回 Conflict。两类记录都只在当前内存存储的克隆之间共享。

LoopStore 按完整 RunKey 保存[默认 ToolLoop 动作检查点](../../../docs/architecture/tool-loop.md)，领取与提交时比较完整旧快照。使用与 SQLite 相同的状态转换、编码检查和容量限制，进程退出后无法恢复。

FactStore 和 SQLite 使用相同的记忆编码与修订检查。写入时在锁内重新执行宿主授权，不要从回调重入存储。过期由 MemoryBank 在读取时检查。删除后保留键与修订号，进程退出后内存记录和删除标记都会丢失。参见[两个后端的共用契约](../sqlite/tests/facts.rs)。
