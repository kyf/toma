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

## 接入后端

在适配器的 `tests/contract.rs` 中包含此模块。每个用例使用全新的测试库或独立命名空间，传入访问同一份空存储的两个句柄。示例见[内存](../../integrations/storage/memory/tests/contract.rs)和 [SQLite](../../integrations/storage/sqlite/tests/contract.rs)。持久化后端还需单独测试重开读取、异常中断、损坏记录和未来格式，不能用模拟成功代替真实数据库结果。

该入口目前只覆盖单次写入 RunStore。实例、工作流、发件箱、模板和预算等其他契约仍按各模块单独验证。其他兼容性要求见[开发标准](../../docs/development/README.md)。
