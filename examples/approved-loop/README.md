# 审批后继续处理跟进单

在仓库根目录运行 `cargo run --locked -p toma-storage-sqlite --example approved-loop`。示例在临时目录创建两个 SQLite 文件，一个保存 Agent 任务，一个模拟 CRM。运行结束后临时目录自动释放。不需要模型密钥、业务账号或常驻服务。

```text
Approved
steps=4 revision=12 answer="Follow-up created"
```

[程序](main.rs)用离线模型生成客户 7 的跟进建议。只有受信宿主能选择写工具、业务操作 ID 和审核人。示例的固定身份和批准条件只用于演示。生产环境必须验证登录与审核权限，展示实际待审快照，并由业务系统再次鉴权和去重。

| 父修订号 | 动作 | 可验证的结果 |
| --- | --- | --- |
| 1、3 | 创建任务并提交模型提案 | 模型调用 ID 为 suggestion-1，没有业务写入 |
| 4、5 | 宿主申请并批准 | 固定操作 ID 为 create-7，关闭连接并释放实例池 |
| 6、7 | 重开后独占写入并确认 | [CRM](../sales-assistant/crm.rs) 保存订单，凭证仅在宿主记录可见 |
| 8 | 宿主同意披露完成状态 | 以 suggestion-1 保存工具结果，只有 status 字段 |
| 10、12 | 继续请求模型，验收回答 | 全程使用四个动作步骤 |

每次变化都比较完整父快照。出现冲突或进程退出后先读取数据库，在 Reconciling 下只查凭证。已归档的写入可通过 `settled_writes()` 核对，不能直接把这些数据发送给模型。真实的服务端持久化、外部凭证与真实模型联调仍须独立验证。

参见[执行协议](../../docs/architecture/tool-loop.md)、[接入步骤](../../docs/guides/README.md)和[恢复测试](../../integrations/storage/sqlite/tests/loops/approval/share.rs)。
