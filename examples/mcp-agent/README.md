# 本地 MCP 客户端和服务端

从仓库根目录运行 `cargo run --locked -p toma-mcp --example mcp-agent`，终端应显示 `"pong"`。

[示例](main.rs)把固定的离线应答 Agent 以 ping 别名显式导出。客户端绑定经宿主认证的作用域，从服务端发现 local__ping。调用方 Runtime 再把这个工具注册到自己的白名单，执行一次调用。服务端使用独立的 Runtime 完成受控分派，客户端校验返回的结构化结果。两个运行时均在本进程内，没有外部服务和模型凭证。

[接入指南](../../docs/guides/README.md)第 37 节说明授权与部署边界。参见[协议子集](../../integrations/tools/mcp/README.md)和[隔离及撤权测试](../../integrations/tools/mcp/tests/server.rs)。
