# 从 SQLite 唤醒长期实例

执行 `cargo run --locked -p toma-storage-sqlite --example sleeping-instance`。示例使用临时数据库和 Echo。每轮重新创建 Runtime、模板池和数据库连接，不调用外部服务。

```text
"first" Sleeping pairs=1 steps=4
"second" Sleeping pairs=2 steps=2
```

[示例](main.rs)第一轮把 TOML 声明的 support 模板固定为 v1，调用 pin 写入 SQLite。用 wake 直接执行，再用 enqueue_event 保存第二条输入并释放连接。第二轮按名称和版本恢复声明，宿主用 SDK 定义核对全部字段及空的子模板清单，重新绑定当前授权和 Echo。无需手工保存实例与事件 ID，程序根据已认证的 Scope 通过 queued_events 分页找回实例键、事件 ID 和修订号，再用 deliver_event 从磁盘读取正文并执行。程序检查 Completed，沿用原有问答、到期时间和剩余步骤。参见[接入指南](../../docs/guides/README.md)及[并发与中断测试](../../integrations/storage/sqlite/tests/instances/inbox.rs)。当前在轮次之间恢复，不会自动重放运行中断时未确认的操作。

## 动态工具失效时的处理

默认 ToolLoop 从用户输入开始时会向模型提供工具定义。`wake` 和 `deliver_event` 在领取前校验这些绑定。已刷新或作用域不匹配的 MCP 工具会触发 `Error::Denied`。此时休眠实例的修订号、剩余步骤和排队事件保持不变，宿主审核新目录并重新组装 Runtime 后，可用原事件 ID 和修订号再次投递。

如果领取后才撤权，宿主应先读取实例和回执，按既有失败或中断规则处理。自定义策略的首个动作无法预判，只在实际分派时检查。参见[SQLite 重开测试](../../integrations/storage/sqlite/tests/checkpoint_bindings.rs)。
