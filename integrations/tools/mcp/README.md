# MCP Client 工具子集

目标协议版本为 [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)。实现 tools/list 分页、命名空间、tools/call、请求 ID 关联、完整结果和 isError 判断。请求带协议元数据。名称采用 `服务名__工具名`，当前限制字母、数字、连字符和下划线，全名至多 64 字节。发现限制为 32 页、1024 项。

[示例](../../../examples/mcp-agent/main.rs)使用本地 Transport 实现。Http 只支持可信宿主预先配置的 HTTPS 端点、完整 JSON 回复和 1 MiB 响应上限。拒绝重定向和 URL 内嵌身份。宿主须限定目标地址及允许发送的数据，不向模型开放 URL 配置。发现时离线编译 inputSchema 和可选的 outputSchema。接受 JSON Schema 2020-12 或省略方言，支持文档内引用，禁止联网和文件检索。正则采用线性匹配引擎，不接受需要回溯的扩展语法。无效输入在发送 tools/call 前返回 InvalidInput。声明了输出契约时会校验 structuredContent。响应顶层 _meta 不进入模型结果。服务端仍需独立鉴权和业务校验。

尚未覆盖 SSE、早期握手、OAuth、input_required、列表订阅或 MCP Server。当前适配器不自动授予远端权限，也不隔离远端服务。离线验证参见[协议测试](tests/protocol.rs)。

## 受控 stdio 管道

宿主负责从受信配置选择服务，并在合适的沙盒里启动进程。Toma 只接收宿主交出的 Tokio 异步管道，不接受启动命令。将进程标准输入的写端、标准输出的读端以及单次请求总时限传给 `Stdio::new(stdin, stdout, Duration::from_secs(10))?`，再将结果交给 `Client::new("finance", transport)?`。宿主保留子进程句柄，单独排空并脱敏 stderr，负责关闭、等待退出和超时回收。

同一连接串行使用，每条 JSON-RPC 消息以换行结束，含换行最多 1 MiB。截止时间包括排队。写完后若调用方取消或超时，会限时尝试发送对应的 notifications/cancelled，随后丢弃连接以隔离迟到回复。写入中断、响应截断、关联 ID 不符、协议错误或异常断开时不盲目重试。重新连接前请先核对有副作用的操作。传输不处理订阅、多路并发、旧版握手或自动进程重启。

[内存管道测试](src/stdio.rs)通过本地模拟对端验证发现、分帧、调用、取消和管道释放。尚未验证外部进程隔离与宿主回收。参考 [stdio 绑定](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio)。
