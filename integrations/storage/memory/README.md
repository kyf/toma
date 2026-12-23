# MemoryStore

`toma_storage_memory::MemoryStore::default()` 提供单进程的 RunStore 和 InstanceStore。克隆实例共用同一份映射和版本检查，新建实例没有旧数据。进程结束即失去检查点，不适合作为真实业务写入的恢复依据。没有自动过期或容量淘汰，宿主需要限制任务数量。

[存储契约](../../../docs/architecture/write-runs.md)和[相同的后端测试](../sqlite/tests/contract.rs)适用于内存与 SQLite。

InstanceIndex 使用 BTreeMap 对编码后的实例键做范围查询，顺序与 SQLite 一致。分页只复制本页的键和至多一个后续键，释放锁后再逐条读取快照。跨页查询期间可能收到新事件。参见[实例发现契约](../sqlite/tests/instances/discovery.rs)。
