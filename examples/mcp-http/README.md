# 使用 MCP HTTP 接口调用一个 Agent

在仓库根目录运行 `cargo run --locked -p toma-mcp --example mcp-http`。无需端口、真实凭据或模型服务。

```text
mcp-http visible=1 output=ticket-7 guest=0 revoked=true
```

[示例](main.rs)把 Echo Agent 以 query 别名显式导出。两个租户使用相同的用户和会话名称。reader 能发现并调用 desk__query，guest 看不到任何工具。撤销 reader 的凭据后，再使用发现时保留的工具会失败。

`HttpEndpoint::client` 使用与 HTTPS 客户端相同的请求构造、响应解析和 Schema 校验，在内存中把 HTTP 请求对象交给服务端。另有[真实 HTTP/1.1 报文测试](../../integrations/communication/http1/tests/mcp.rs)，使用 Tokio 双向流验收 401、发现与调用。

## 接入宿主

- 由可信代码选择要公开的 Agent、别名和说明。导出前检查其模型、工具、沙盒和可读数据。显式写入工具不能导出。
- 通过 `HttpEndpoint::new` 注入宿主认证回调、固定主机名、并发上限和时限。将 `POST /mcp` 交给 `handle`。身份只能由宿主认证得到，正文中声明的身份无效。
- 另一进程中的可信客户端可用 `Http::new("https://desk.invalid/mcp")?.authenticated("desk", scope, token)?` 创建绑定调用者的 Client。示例域名仅作说明。宿主保管令牌，确保令牌与 Scope 对应且不重新分配。不要把凭据放进 URL、模型输入或日志。

目前服务端只返回单个 JSON 响应。宿主负责连接和 TLS、限制头部、检测断连并取消处理 Future。未做第三方服务或真实认证源联调。详见[传输约定](../../integrations/tools/mcp/README.md)。
