# MCP Client 工具子集

目标协议版本为 [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)。实现 tools/list 分页、命名空间、tools/call、请求 ID 关联、完整结果和 isError 判断。请求带协议元数据。名称采用 `服务名__工具名`，当前限制字母、数字、连字符和下划线，全名至多 64 字节。发现限制为 32 页、1024 项。

[示例](../../../examples/mcp-agent/main.rs)使用本地 Transport 实现。Http 只接受可信宿主预先配置的 HTTPS 端点。拒绝重定向和 URL 内嵌身份。宿主须限定目标地址及允许发送的数据，不向模型开放 URL 配置。发现时离线编译 inputSchema 和可选的 outputSchema。接受 JSON Schema 2020-12 或省略方言，支持文档内引用，禁止联网和文件检索。正则采用线性匹配引擎，不接受需要回溯的扩展语法。无效输入在发送 tools/call 前返回 InvalidInput。声明了输出契约时会校验 structuredContent。响应顶层 _meta 不进入模型结果。服务端仍需独立鉴权和业务校验。

尚未覆盖早期握手、OAuth、input_required、列表订阅或 MCP Server。当前适配器不自动授予远端权限，也不隔离远端服务。离线验证参见[协议测试](tests/protocol.rs)。

## Streamable HTTP

按 [2026-07-28 的 HTTP 绑定](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http) 实现单次请求子集。将 `Http::new(endpoint)?` 传给 `Client::new("finance", transport)?`。每次 POST 的头部与请求体使用相同协议版本、方法和工具名。超时 20 秒，禁用自动重试。请求体不超过 1 MiB，响应只接受状态码 200 和唯一的 Content-Type。

- application/json 要求单个 JSON-RPC 响应。text/event-stream 按字节增量读取，支持 UTF-8 跨块、CR、LF、CRLF、注释和多行 data。首个匹配请求 ID 的完整响应结束读取。缺少事件分隔空行、错误 ID、非法编码、截断和服务端反向请求均报错。
- HTTP 与 stdio 在等候回复期间丢弃进度和日志通知，避免把它们送入模型。单次响应累计最多 1 MiB，含通知和流内注释。取消 HTTP Future 会丢弃请求或响应流，不能据此断定外部操作已回滚。不自动重连或重放。
- [传输测试](src/streamable.rs)使用真实的 reqwest 请求构造和内存响应，不发网络请求。已覆盖列表发现、工具调用、响应配对、通知、超限和失败路径。实际 TLS 链路、代理缓冲与远端取消仍需联调。

## 受控 stdio 管道

宿主负责从受信配置选择服务，并在合适的沙盒里启动进程。Toma 只接收宿主交出的 Tokio 异步管道，不接受启动命令。将进程标准输入的写端、标准输出的读端以及单次请求总时限传给 `Stdio::new(stdin, stdout, Duration::from_secs(10))?`，再将结果交给 `Client::new("finance", transport)?`。宿主保留子进程句柄，单独排空并脱敏 stderr，负责关闭、等待退出和超时回收。

同一连接串行使用，每条 JSON-RPC 消息以换行结束，含换行最多 1 MiB。截止时间包括排队。写完后若调用方取消或超时，会限时尝试发送对应的 notifications/cancelled，随后丢弃连接以隔离迟到回复。写入中断、响应截断、关联 ID 不符、协议错误或异常断开时不盲目重试。重新连接前请先核对有副作用的操作。传输不处理订阅、多路并发、旧版握手或自动进程重启。

[内存管道测试](src/stdio.rs)通过本地模拟对端验证发现、分帧、调用、取消和管道释放。尚未验证外部进程隔离与宿主回收。参考 [stdio 绑定](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio)。

## 把单个 MCP 工具绑定到隔离进程

宿主提供通过平台验收的 [ProcessBackend](../../sandbox/process/README.md) 和资源额度。下例假设宿主已经构造 supervisor、模型 model 和固定的 ToolSpec。ToolSpec.name 填服务端原名 count，假设服务端未声明 outputSchema。

```rust
let isolated = toma_mcp::IsolatedTool::new(supervisor, "crm", spec, None)?;
let runtime = toma::Runtime::new(model).sandbox(isolated)?;
let agent = toma::Agent::builder("sales").isolated_tool("crm__count").build()?;
```

只向模型展示宿主固定的描述。运行时核对隔离绑定和策略，输入通过本地校验后才启动新作业。每次在新管道上查询工具列表，名称和输入、输出 Schema 必须与宿主配置一致。即使 Schema 语义等价但 JSON 值不同也拒绝。只有匹配后才发送 tools/call。随后校验业务回复并回收作业。工具列表、日志和原始会话身份不传入模型。清理结果未知时不交付业务回复，也不自动重放。真实隔离仍由宿主后端提供，内存测试不能替代平台验证。
