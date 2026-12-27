# 从 HTTP 入口恢复已审批的销售跟进单

在仓库根目录运行 `cargo run --locked -p toma-server --example http-write-recovery`。示例用两个临时 SQLite 文件分别模拟运行检查点与 CRM。宿主先提交并审核客户 7 的跟进申请，然后重开检查点，连续两次通过 HTTP 处理器恢复同一操作。

```text
{"phase":"Completed"}
{"phase":"Completed"}
orders=1
```

[组装代码](main.rs)直接构造 HTTP 请求，没有监听端口。测试凭据和固定客户规则仅用于离线验证。

## 如何接入

1. 在受信宿主内创建写入申请。审批人核对原始参数并明确给出决定。恢复入口不提供申请、审批、修改参数或换工具的能力。
2. 为已认证的 Scope 和导出别名建立受控的操作代号映射。示例把 `support` 和 `ticket-7` 映射到同一条已知 RunKey。只向获准执行这条写入的主体提供映射。不要从请求字符串拼接数据库键。
3. 宿主显式将 `POST /v1/writes/resume` 挂载到 `Server::handle_write_resume`，提供存储、具体的强类型写入工具和查询映射的函数。原有 `Server::handle` 仍只接受 `/v1/runs`。
4. 客户端使用宿主签发的凭据，正文只发送 `{"agent":"support","operation":"ticket-7"}`。成功响应仅包含阶段。请求可能执行已批准的写入，不能把它当作只读状态查询。管理端如需业务回执，应在受权环境内单独读取。

## 进程退出后会发生什么

| 退出位置 | 重开和恢复三次后的阶段 | 实际跟进单数 |
| --- | --- | --- |
| 已批准，尚未预留写入 | Completed | 1 |
| 已预留写入，尚未调用 CRM | Reconciling | 0 |
| CRM 已提交，检查点尚未保存回执 | Completed | 1 |

已预留写入后，后续请求只按原操作 ID 查询外部凭证。没有查到记录时仍保留 Reconciling，交由宿主核对。在此阶段换 ID 重建申请可能导致重复写入。单次写入的预留与外部业务提交分别进行，外部系统必须独立执行权限检查和幂等控制。

运行 `cargo test --locked -p toma-server --test writes` 复现[子进程退出、并发、身份变化和错误回执测试](../../apps/toma-server/tests/writes.rs)。参见 [HTTP 约定](../../apps/toma-server/README.md)与[写入状态机](../../docs/architecture/write-runs.md)。
