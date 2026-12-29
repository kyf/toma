# 可恢复写入的检查点

参见 [WriteRun 接入说明](../guides/README.md)与[销售助手重启测试](../../examples/sales-assistant/README.md)。当前每份 RunState 跟踪一次需要审批、可能产生外部副作用的动作。普通 Runtime::run 和 Session 仍只保存在内存。一个完整的多步 Agent 任务可能包含多个这样的动作。本文定义的状态机只覆盖单次写入。

## 身份与恢复

宿主按已认证 Scope、实例 ID、任务 ID 和运行 ID 创建 RunKey。Scope 中租户、主体和会话都参与定位。每段非空、最长 256 个 UTF-8 字节，不接受控制字符。使用完整字段编码，避免把字符串连接产生的相同前缀视为同一身份。

- 同一次恢复保留六个字段。重新尝试时替换运行 ID，保留业务操作 ID。租户、主体、实例、任务、工具名和调用 ID 构成 operation_id。相同任务下不同操作须有不同调用 ID。操作 ID 由受信宿主提供。重新审批新参数时必须使用新的业务操作 ID。
- WriteIntent 固定 Agent 名与定义版本、工具版本、调用 ID、参数、绝对过期时间。业务系统必须对 operation_id 去重，拒绝同一键携带冲突参数，支持凭证查询和再次鉴权。
- RunStore 是低层受信接口，不负责认证、业务授权或判断墙钟时间。禁止把任意 Transition 暴露为外部接口。只有宿主能选择存储、构造 Scope 或确认审批身份。

```mermaid
stateDiagram-v2
    [*] --> WaitingApproval: 提交
    WaitingApproval --> Approved: 通过
    WaitingApproval --> Rejected: 拒绝
    WaitingApproval --> Expired: 到期
    WaitingApproval --> Cancelled: 取消
    Approved --> Expired: 到期
    Approved --> Cancelled: 取消
    Approved --> Reconciling: 先持久化写入资格
    Reconciling --> Completed: 拿到业务凭证
```

只有成功将 Approved 推进到 Reconciling 的调用者可以首次发出写入。恢复时看到 Reconciling 一律先查凭证。即使实际上还未发出请求，也不能仅据缺少回执就重发。查不到时留在原状态等待核对，无法判明的取消不能当作未写入。终态不接受后续转换。

## 存储与审计

[存储接口](../../crates/toma-storage/src/lib.rs)提供 load 和 commit。创建要求预期修订号为 0，每次合法变更增加 1。并发提交同一修订号至多一个成功。Conflict 要求重读。InvalidTransition 表示当前阶段不允许该操作。Storage 包含格式异常、事务失败等，不能按空状态初始化。

格式 1 把作用域绑定和最多四次有序转换一起原子保存，检查点最多 1 MiB，初始提交保留 4 KiB 供审批人与凭证使用。恢复会验证格式、身份和整个转换序列。还原第一条提交的紧凑 JSON 后按相同上限核算字节，后续审批与回执可使用当初预留的空间。首次提交缺少预留空间返回 InvalidInput，恢复遇到同类异常则返回 Storage 并保留原记录。状态包含敏感输入，只能交给受信主体。changes_since(revision) 只提供该修订号之后的阶段和序号，消费者用 RunKey 与修订号去重，不回放动作。这里的修订号和运行时 RunEvent 的 sequence 独立。

- [内存](../../integrations/storage/memory/README.md)适合短期测试。
- [SQLite](../../integrations/storage/sqlite/README.md)适合单机持久化。中断后重新打开同一文件，使用相同 RunKey。
- [共同测试](../../tests/compatibility/README.md)覆盖并发、终态、载荷限制、失败回滚、越权键查询和事件脱敏。[SQLite 专项测试](../../integrations/storage/sqlite/tests/contract.rs)覆盖重开和损坏记录保护。状态校验不能防止具有数据库写权限的攻击者篡改记录。存储访问和备份由宿主保护。

## 提交回执

每次写入前，WriteRun 使用预期的上一份状态和本次变更推演完整记录。返回的键、历史、审批人、终态和业务凭证都必须相符。回执不匹配时返回 Storage。事务可能已经生效，应保留原键，重新加载并核对。已领取的写入只查凭证。完成后交付前复核授权。参见[提交后故障注入](../../integrations/storage/sqlite/tests/recovery/receipts.rs)。
