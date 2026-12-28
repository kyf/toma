# 使用 MCP HTTP 接口调用一个 Agent

在仓库根目录运行 `cargo run --locked -p toma-mcp --example mcp-http`。无需端口、真实凭据或模型服务。

```text
mcp-http visible=1 output=ticket-7 guest=0 revoked=true stale=true
```

[示例](main.rs)把 Echo Agent 以 query 别名显式导出。两个租户使用相同的用户和会话名称。reader 能发现并调用 desk__query，guest 看不到任何工具。宿主用 `client.refresh_for_review()` 读取完整目录，检查名称和说明后调用 `accept()` 保留初始快照。收回 query 导出权限后，`changes_since` 会报告移除。重新导出时，相对空目录报告新增，相对初始快照没有差异。示例重新接受后使用新引用，原引用仍返回 `Error::Denied`。最后撤销 reader 的凭据，服务端也会拒绝新引用发出的调用。

`HttpEndpoint::client` 使用与 HTTPS 客户端相同的请求构造、响应解析和 Schema 校验，在内存中把 HTTP 请求对象交给服务端。另有[真实 HTTP/1.1 报文测试](../../integrations/communication/http1/tests/mcp.rs)，使用 Tokio 双向流验收 401、发现与调用。

## 接入宿主

- 由可信代码选择要公开的 Agent、别名和说明。导出前检查其模型、工具、沙盒和可读数据。显式写入工具不能导出。
- 通过 `HttpEndpoint::new` 注入宿主认证回调、固定主机名、并发上限和时限。将 `POST /mcp` 交给 `handle`。身份只能由宿主认证得到，正文中声明的身份无效。
- 另一进程中的可信客户端可用 `Http::new("https://desk.invalid/mcp")?.authenticated("desk", scope, token)?` 创建绑定调用者的 Client。示例域名仅作说明。宿主保管令牌，确保令牌与 Scope 对应且不重新分配。不要把凭据放进 URL、模型输入或日志。

目前服务端只返回单个 JSON 响应。宿主负责连接和 TLS、限制头部、检测断连并取消处理 Future。未做第三方服务或真实认证源联调。详见[传输约定](../../integrations/tools/mcp/README.md)。

## 使用 Python 通过本机 TCP 验收

在仓库根目录执行 `python3 examples/mcp-http/run.py`。需要 Python 3 标准库、稳定版 Rust 和绑定本机临时端口的权限。无需安装 Python MCP SDK。成功时输出以下摘要。

```text
mcp-loopback visible=1 guest=0 call=true disconnect=true revoked=true stopped=true
```

[Python 客户端](run.py)编译并启动[一次性宿主](loopback.rs)。宿主用现有 Http1 和 HttpEndpoint 处理请求，仅绑定 127.0.0.1 的临时端口。两枚一次性令牌、撤权命令与停止信号走父子进程的管道。令牌不能相同，接收不完整或重复的令牌时不会打开监听器。凭据不会写入参数、URL 或验收摘要。

| 场景 | 验收条件 |
| --- | --- |
| 版本和报文 | 固定版本 2026-07-28。旧版 initialize、版本冲突、工具名称冲突、重复 ID 字段均返回 400，带 Origin 返回 403 |
| 授权 | reader 只发现 query。guest 看不到工具，调用受限名称和不存在的名称得到同一个 JSON-RPC 错误 |
| 调用 | 通过 HTTP/1.1 传递中文工单和大于 2 的 53 次方的整数 ID。回复只包含导出契约中的结果 |
| 连接中断 | 留下最后一个字节不发送。无效凭据探针先收到 429，断开后恢复为 401，再用有效凭据成功调用 |
| 收回凭据 | 第二次暂停传输，宿主通过管道确认撤权后才补齐正文。当前请求和后续发现都返回 401，另一租户仍可发现自己的空目录 |

宿主最多接收 4 个并发连接，MCP 请求名额为 1。端点限时 4 秒，单连接限时 5 秒，监听总时限 15 秒。关闭控制管道后停止接收。该用例只验证本机明文传输和固定工具子集，不开放控制接口，不向外部连接提供服务。远端 TLS、真实身份系统和第三方 MCP 实现仍需独立联调。
