# MCP 工具子集

目标协议版本为 [2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/server/tools)。实现 tools/list 分页、命名空间、tools/call、请求 ID 关联、完整结果和 isError 判断。请求带协议元数据。名称采用 `服务名__工具名`，当前限制字母、数字、连字符和下划线，全名至多 64 字节。发现限制为 32 页、1024 项。

[示例](../../../examples/mcp-agent/main.rs)使用本地 Transport 实现。Http 只接受可信宿主预先配置的 HTTPS 端点。拒绝重定向和 URL 内嵌身份。宿主须限定目标地址及允许发送的数据，不向模型开放 URL 配置。发现时离线编译 inputSchema 和可选的 outputSchema。接受 JSON Schema 2020-12 或省略方言，支持文档内引用，禁止联网和文件检索。正则采用线性匹配引擎，不接受需要回溯的扩展语法。无效输入在发送 tools/call 前返回 InvalidInput。声明了输出契约时会校验 structuredContent。响应顶层 _meta 不进入模型结果。服务端仍需独立鉴权和业务校验。

尚未覆盖早期握手、OAuth、input_required、列表订阅或常驻服务端监听。当前适配器不自动授予远端权限，也不隔离远端服务。离线验证参见[协议测试](tests/protocol.rs)。

## 显式刷新工具目录

首次调用 `client.discover().await?`，宿主确认目录或授权发生变化时调用 `client.refresh().await?`。两种入口共用同一套刷新规则。参见[本机示例](../../../examples/mcp-http/README.md)与[分页和并发测试](tests/refresh.rs)。

- 一个 Client 只允许一次扫描。开始执行刷新时就撤销该客户端以往交付的全部工具引用，包括名称和 Schema 没变的工具。重叠的扫描返回 `Error::Conflict`，不会发出第二组请求。尚未轮询的 Future 没有副作用。
- 依次检查所有分页、游标、命名、输入和输出 Schema。只有完整成功才返回新列表。空列表也是有效结果。失败、超时或取消均不恢复旧引用。宿主需要重新核准允许使用的定义，再注册到运行时。
- 旧引用的 `spec()` 与 `call()` 返回 `Error::Denied`。等待中的调用会收到撤销通知，交付前再查一次。该机制不回滚已经发出的业务动作。stdio 取消可能关闭原管道，宿主需要核对结果并按需建立新连接，不能自动重放。
- 版本仅在当前 Client 内生效。不同客户端的同名工具互不影响。没有后台轮询、服务端变更订阅或跨页快照保证。发现不代表永久授权，服务端仍须逐次检查身份和业务权限。

升级时留意重复调用 `discover()` 的行为变化。旧版本允许保留此前发现的引用。现在刷新会使旧引用失效。宿主核准新目录后需重新组装 Runtime。

## 宿主审核目录变化

需要人工或业务规则复核时使用 `client.refresh_for_review().await?`。它与 `refresh` 共用发现和撤销流程。[HTTP 示例](../../../examples/mcp-http/main.rs)演示了收回和重新导出时的审核过程。

1. `review.entries()` 以带命名空间的全名为键，提供已校验的说明、输入 Schema 和可选输出 Schema。内容来自远端，按不可信材料处理。首次审核需要确认允许的工具及其定义。
2. 已有基准时用 `review.changes_since(&baseline)?`。结果按全名排序，报告新增、移除和变更。变更分别标记说明、输入、输出三个字段，包含输出 Schema 从无到有或被删除。比较解析后的 JSON 值，忽略目录顺序和分页位置，不判断 Schema 语义等价性。其他远端字段不参与比较。
3. 宿主接受后通过 `let (baseline, tools) = review.accept()?;` 取出这个版本的快照与原工具引用，不会额外请求远端。再按业务许可选择、注册工具。差异为空也不代表获得授权。拒绝时直接丢弃待审核目录，宿主可沿用此前的比较基准。
4. 快照只保留元数据和客户端的弱引用，不能调用工具。不同客户端即使同名也不可交叉比较。新扫描一开始，尚未接受的旧目录就不能继续比较或交付，空目录也遵循此规则。审核不会自动写入审批记录或替换运行中的工具。参见[目录审核测试](tests/refresh/review.rs)。

## Runtime 公开工具说明的时机

注册时 Runtime 复制工具说明和输入 Schema，供请求构造和恢复计划比对。每轮向模型提供工具时，Runtime 在准备请求前、提交预算预留前和最终调用模型前检查本轮选中的绑定。一个绑定失效，整轮返回 `Error::Denied`，不会偷偷删掉该工具继续调用。已提交的预留仍按原规则记账。流式和普通调用共用此检查。参见[集成测试](tests/runtime_offers.rs)。

- 已绑定身份的客户端逐项比对租户、用户与会话。所有客户端都检查本地目录是否已经刷新。`Client::new` 不会推断底层传输的身份。对 stdio 和自定义传输，可使用 `Client::scoped(namespace, transport, scope)` 绑定宿主认证的作用域。Scope 仅用于本地校验，不会随请求发送。绑定不承担对端认证或进程隔离职责。客户端无法通过本地检查知道远端是否已撤权，宿主应及时刷新，服务端仍须鉴权。
- 策略可以隐藏工具定义，直接执行工具时仍须检查绑定。其他 Agent 未选中的工具不会阻塞该次请求。检查不修改已保存的历史，也无法收回已经交给模型或传输层的数据。
- 自定义动态工具可实现 `DynTool::check_binding`。这是本地、无副作用的同步检查，静态工具默认通过。业务授权仍由工具在执行时落实。

## 响应字段与关联

内置 HTTP JSON、SSE 事件和 stdio 行帧共用[原始报文解码器](src/wire.rs)。每个对象的字段名经 JSON 反转义后须唯一。遇到两个同名字段时即使值相同也返回 `Error::Protocol`。检查发生在匹配 ID、丢弃通知、校验工具 Schema 和交付结果之前，覆盖数组内的对象和嵌套元数据。stdio 遇到协议错误后停用该管道，不重放旧请求。

合法响应仍可包含数组、空值、有符号数、浮点值和无符号整数，兄弟对象允许使用相同字段名。服务端请求仍限制为固定工具子集。自定义 Transport 直接返回已解析的 Value，须由实现方在读取原始字节时检查重复字段。参见[三种传输的共用样本](src/response_tests.rs)。

## Streamable HTTP

按 [2026-07-28 的 HTTP 绑定](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http) 实现单次请求子集。将 `Http::new(endpoint)?` 传给 `Client::new("finance", transport)?`。每次 POST 的头部与请求体使用相同协议版本、方法和工具名。超时 20 秒，禁用自动重试。请求体不超过 1 MiB，响应只接受状态码 200 和唯一的 Content-Type。

- application/json 要求单个 JSON-RPC 响应。text/event-stream 按字节增量读取，支持 UTF-8 跨块、CR、LF、CRLF、注释和多行 data。首个匹配请求 ID 的完整响应结束读取。缺少事件分隔空行、错误 ID、非法编码、截断和服务端反向请求均报错。
- HTTP 与 stdio 在等候回复期间丢弃进度和日志通知，避免把它们送入模型。单次响应累计最多 1 MiB，含通知和流内注释。取消 HTTP Future 会丢弃请求或响应流，不能据此断定外部操作已回滚。不自动重连或重放。
- [传输测试](src/streamable.rs)使用真实的 reqwest 请求构造和内存响应，不发网络请求。已覆盖列表发现、工具调用、响应配对、通知、超限和失败路径。实际 TLS 链路、代理缓冲与远端取消仍需联调。

## 宿主挂载的 HTTP 服务端

[HttpEndpoint](src/endpoint.rs) 把单个 `POST /mcp` 交给同一份 [Server](src/server.rs)。使用[双租户示例](../../../examples/mcp-http/README.md)检查发现、调用和撤权。仅实现仓库已有的固定版本工具子集。没有跨版本回退、旧版初始化协商、订阅、OAuth、浏览器跨域或服务器推送。

- 构造时固定规范化的 HTTPS 主机名，可带非默认端口。宿主提供受保护的连接、报文分帧、头部限制、读写时限和非阻塞的令牌查询。Host 必须唯一且与配置完全一致。拒绝查询串、任何 Origin、冲突的绝对请求地址、压缩、Transfer-Encoding 和尾部字段。
- 每次请求只接受一个 Bearer 凭据。先认证再读正文，在正文结束、运行时动作和交付处复核同一 Scope。Server 继续按别名检查权限。客户端 `Http::authenticated` 将令牌标记为敏感并绑定调用者。宿主必须保证令牌不会改发给其他身份。
- 正文为 application/json，Accept 同时声明 application/json 和 text/event-stream。Mcp-Protocol-Version、Mcp-Method 与正文必须一致。tools/call 额外要求唯一且相同的 Mcp-Name，tools/list 不能提供该头。拒绝重复 JSON 键，包括转义后同名的字段。请求只接受对象、字符串、布尔和无符号整数。未识别的元数据不参与授权。
- 请求与响应各限 1 MiB。至多读取 4096 个数据帧，校验声明长度和实际长度。并发上限可设为 1 至 1024，时限大于零且不超过 300 秒。处理器超时返回 408，满载返回 429，凭据错误返回 401。HTTP 错误正文为空，成功传输使用 200，工具和业务失败仍按 JSON-RPC 处理。所有响应禁止缓存。
- 取消处理 Future 会释放本次名额、丢弃未结束的运行。已经开始的外部动作可能仍然生效。运行时与传输均不自动重试。宿主必须对阻塞任务和外部资源单独实施隔离与回收。

[处理器测试](tests/endpoint.rs)验证客户端往返、协议、授权与资源限制。[连接测试](../../communication/http1/tests/mcp.rs)将处理器挂到本仓库 HTTP/1.1 适配器，使用内存双向流。另有[独立 Python 回环客户端](../../../examples/mcp-http/README.md)，在本机 TCP 临时端口验证授权发现、调用、断开回收、传输中收回凭据和停止接收。均不访问外部业务服务。

## 受控 stdio 管道

宿主负责从受信配置选择服务，并在合适的沙盒里启动进程。Toma 只接收宿主交出的 Tokio 异步管道，不接受启动命令。将进程标准输入的写端、标准输出的读端以及单次请求总时限传给 `Stdio::new(stdin, stdout, Duration::from_secs(10))?`，再将结果交给 `Client::new("finance", transport)?`。宿主保留子进程句柄，单独排空并脱敏 stderr，负责关闭、等待退出和超时回收。

同一连接串行使用，每条 JSON-RPC 消息以换行结束，含换行最多 1 MiB。截止时间包括排队。写完后若调用方取消或超时，会限时尝试发送对应的 notifications/cancelled，随后丢弃连接以隔离迟到回复。写入中断、响应截断、关联 ID 不符、协议错误或异常断开时不盲目重试。重新连接前请先核对有副作用的操作。传输不处理订阅、多路并发、旧版握手或自动进程重启。

[内存管道测试](src/stdio.rs)通过本地模拟对端验证发现、分帧、调用、取消和管道释放。Unix 上还可运行 `cargo test --locked -p toma-mcp --test stdio_process`。需要系统 Python 3 和创建本机子进程的权限。

[宿主测试](tests/stdio_process.rs)只启动仓库内固定的[受信 Python 程序](tests/fixtures/stdio_peer.py)。子进程使用独立的标准输入、标准输出与同步信号管道，清空继承环境。验证工具发现与命名、参数校验、含中文和换行的调用、所有权释放后的正常退出。取消时先等待对端确认已收件，再检查通知与请求编号匹配以及管道关闭。另测中途截断和异常退出后原通道不可重用。宿主检查退出状态，等待超时时回收子进程。

此处验证管道与生命周期。未授予模型启动进程的权限，未提供不可信脚本隔离。参考 [stdio 绑定](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio)。

## 把单个 MCP 工具绑定到隔离进程

宿主提供通过平台验收的 [ProcessBackend](../../sandbox/process/README.md) 和资源额度。下例假设宿主已经构造 supervisor、模型 model 和固定的 ToolSpec。ToolSpec.name 填服务端原名 count，假设服务端未声明 outputSchema。

```rust
let isolated = toma_mcp::IsolatedTool::new(supervisor, "crm", spec, None)?;
let runtime = toma::Runtime::new(model).sandbox(isolated)?;
let agent = toma::Agent::builder("sales").isolated_tool("crm__count").build()?;
```

只向模型展示宿主固定的描述。运行时核对隔离绑定和策略，输入通过本地校验后才启动新作业。每次在新管道上查询工具列表，名称和输入、输出 Schema 必须与宿主配置一致。即使 Schema 语义等价但 JSON 值不同也拒绝。只有匹配后才发送 tools/call。随后校验业务回复并回收作业。工具列表、日志和原始会话身份不传入模型。清理结果未知时不交付业务回复，也不自动重放。真实隔离仍由宿主后端提供，内存测试不能替代平台验证。

## 进程内 MCP Server

[Server](src/server.rs)提供与本仓库 Client 自测互通的 2026-07-28 工具子集。只处理宿主交付的 JSON 值，不开放端口、不启用 HTTP 或 stdio 服务，不提供身份认证。版本和范围仅对应本仓库的离线样本，尚未做外部一致性验证。

- 初始目录为空。宿主为每个别名显式提供描述、Runtime 与 Agent。只公开别名、描述和固定输入输出 Schema。别名最多 61 字节，命名空间与双下划线拼接后总长最多 64 字节。最多 64 项，单页按别名升序返回。不公开内部工具列表、指令或运行历史。
- 只接受带无符号整数 ID 的单条 JSON-RPC 2.0 请求，params._meta 中的 io.modelcontextprotocol/protocolVersion 必须等于 VERSION。tools/list 没有游标。tools/call 接受名称和仅包含 input 的参数对象，输入为非空白文本，最多 64 KiB。未知方法返回 -32601，非法参数、未授权别名和未知别名返回 -32602。外层格式错误、超限或缺少合法作用域直接返回 Rust 错误。
- 成功结果通过 structuredContent.output 返回执行结果，同时保留文本内容。错误、撤权和超出编码字节上限的业务结果仅返回固定失败信息与 isError。紧凑 JSON 请求与响应上限均为 1 MiB。宿主仍须在反序列化前限制原始帧大小和深度。
- 作用域来自经过认证的宿主参数，任何元数据都不能切换身份。导出授权在发现、调用、运行时动作与交付时检查。原 Runtime 规则、沙盒绑定、步数和输出契约继续生效。显式含 write_tools 的定义被拒绝。普通 Rust 工具仍是受信代码，导出前应审查全部依赖、读取权限和副作用。
- 新增的 Server::client 绑定单个 Scope，拒绝其他身份调用其发现的工具。原 Client::new 仍由外部 Transport 管理凭证。两者都不能把一次发现当作持续授权。请求 ID 只关联回复，不做业务去重。调用发生后丢失回执或撤权不代表操作已经撤回，不能据此自动重发。

运行 `cargo test --locked -p toma-mcp --test server` 验证[服务端边界](tests/server.rs)，运行 `cargo run --locked -p toma-mcp --example mcp-agent` 验证[真实客户端与本地服务端往返](../../../examples/mcp-agent/main.rs)。
