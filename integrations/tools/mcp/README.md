# MCP Client 工具子集

目标协议版本为 [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)。实现 tools/list 分页、命名空间、tools/call、请求 ID 关联、完整结果和 isError 判断。请求带协议元数据。名称采用 `服务名__工具名`，当前限制字母、数字、连字符和下划线，全名至多 64 字节。发现限制为 32 页、1024 项。

[示例](../../../examples/mcp-agent/main.rs)使用本地 Transport 实现。Http 只支持可信宿主预先配置的 HTTPS 端点、完整 JSON 回复和 1 MiB 响应上限。拒绝重定向和 URL 内嵌身份。宿主须限定目标地址及允许发送的数据，不向模型开放 URL 配置。动态参数目前仅检查对象形状，完整 Schema 及领域校验仍需服务端实施。

尚未覆盖 SSE、stdio、早期握手、OAuth、input_required、列表订阅或 MCP Server。当前适配器不自动授予远端权限，也不隔离远端服务。离线验证参见[协议测试](tests/protocol.rs)。
