# 跨后端契约测试

[RunStore 公共用例](run_store.rs)只依赖存储接口、核心类型、serde_json 和 Tokio。内存后端使用指向同一映射的两个句柄，SQLite 使用同一临时库的两条独立连接。验证命令如下。

```bash
cargo test --locked -p toma-storage --test write_limits
cargo test --locked -p toma-storage-memory -p toma-storage-sqlite --test contract
```

| 验收入口 | 要验证的行为 |
| --- | --- |
| contract | 创建独占、作用域隔离、同一修订只有一个审批者成功、保留凭证、终态不可逆、事件脱敏 |
| rejected_changes_are_atomic | 非法提交不留记录，审批人或回执非法时不推进修订，过期修订不覆盖状态，失败后仍能从原修订继续 |
| [检查点边界](../../crates/toma-storage/tests/write_limits.rs) | 初始提交刚好预留 4 KiB 时可完成全部四个阶段，少预留一字节时拒绝创建和恢复 |

## 长期实例的收件和发件

[公共消息用例](mailbox.rs)通过真实 InstancePool 调用两个存储句柄。后端测试需要在开发依赖中引入 toma、serde_json 和 Tokio，业务运行库无需增加依赖。每项从一份独立的空存储开始。示例见[内存入口](../../integrations/storage/memory/tests/mailbox.rs)和 [SQLite 入口](../../integrations/storage/sqlite/tests/instances.rs)。

```bash
cargo test --locked -p toma-storage --test admission --test instance_limits
cargo test --locked -p toma-storage-memory --test mailbox
cargo test --locked -p toma-storage-sqlite --test instances
```

| 验收入口 | 可观察结果 |
| --- | --- |
| [实例提交回执](../../integrations/storage/sqlite/tests/instances/ack.rs) | 真实写入后返回同修订号的不同快照，或在交付前撤销模板权限。核对存储中保留的真实结果，拒绝交付错误回执 |
| [发件箱回执](../../integrations/storage/sqlite/tests/instances/outbox_ack.rs) | 返回另一实例的回执、不同正文或期限、错误终态和不可能的入队修订，原 ID 仍可用于核对 |
| [实例快照边界](../../crates/toma-storage/tests/instance_limits.rs) | 休眠与排队恰好预留时均能从修订 9 领取到修订 10。恢复时拒绝少留一个字节的快照，原始大小和紧凑编码分开计量 |
| inbox、outbox | 稳定 ID、单槽背压、并发重投、失败与撤回终态、模型调用计数 |
| lost_reply | 真实提交完成后向调用方返回错误。另一句柄按原 ID 查询和重试，完成后旧回执仍可读取，下一条消息保持不变 |
| failed_transfer_is_atomic | 发件和收件快照分别可存，合并时正文转义导致超限。两份快照保持原样，撤回后可再投递 |
| isolate、revoke_in_transaction | 租户、主体、会话、实例 ID 逐项隔离。跨键命令与锁内撤权均被拒绝，重复请求也要验权 |

[入队修订验证](../../crates/toma-storage/tests/admission.rs)枚举直接唤醒与收件执行的先后顺序，按实际可达的状态检查回执组合。SQLite 还使用临时库触发器验证两个写入之间出错时一起回滚，以及重复读取已结算回执无需更新记录。跨进程重开和故障注入见[专项用例](../../integrations/storage/sqlite/tests/instances/outbox.rs)。

## 授权分页发现

[发现用例](discovery.rs)由 mailbox 模块引入，执行上述两条后端命令即可。测试适配器统计实例快照和发件箱的实际读取次数，发现路径若试图写入则测试失败。

| 验收入口 | 可观察结果 |
| --- | --- |
| filtered | 限额按扫描过的实例计。无权、过期、休眠、处理中和已关闭的实例不会出现在事件列表中，空页仍能继续 |
| changes | 收发两端均可换句柄翻页。作用域改变时拒绝游标，不读取快照。游标之后新增的实例出现在后续页，之前新增的需从头扫描 |
| access | 撤权后不读取发件箱。读取期间撤权也不交付结果或暴露发件箱错误。并发入队后能读到下一个待发 ID |

[SQLite 重开](../../integrations/storage/sqlite/tests/instances/discovery.rs)另验已撤权实例的异常发件箱不影响后续页的受权实例，授权恢复后损坏数据报错并保留原值。

## 按页转交离线事件

[转交用例](flush.rs)和发现用例使用同一对后端入口。可单独执行 `cargo test --locked -p toma-storage-memory --test mailbox -p toma-storage-sqlite --test instances flush_batch`。

- pages 验证每个实例只尝试最早的一条，不调用模型。收件槽已满不阻断其他实例。跨作用域游标被拒绝。
- cancel 在真实提交后丢弃回执并触发取消。另一个句柄查询和重试原 ID 后，从首页继续处理余下两条。
- revoke 在第二次提交后撤权。第一项的明细也从结果中隐藏，第三项没有入队。恢复权限后重新核对实际状态。
- [SQLite 专项](../../integrations/storage/sqlite/tests/instances/outbox.rs)在第一项提交后直接退出子进程。重开后只转交剩余两项。另验同页后续快照损坏时不开始本页写入，预取下一页键不会读取对应快照。

## 接入后端

在适配器的 `tests/contract.rs` 中包含此模块。每个用例使用全新的测试库或独立命名空间，传入访问同一份空存储的两个句柄。示例见[内存](../../integrations/storage/memory/tests/contract.rs)和 [SQLite](../../integrations/storage/sqlite/tests/contract.rs)。持久化后端还需单独测试重开读取、异常中断、损坏记录和未来格式，不能用模拟成功代替真实数据库结果。

当前公共入口覆盖单次写入、实例收发消息、分页发现与按页转交。工作流、模板和预算等其他契约仍按各模块单独验证。其他兼容性要求见[开发标准](../../docs/development/README.md)。
