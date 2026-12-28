# HTTP/1.1 连接适配器

`toma-http1` 使用 Hyper 将字节流解析为请求，并将响应写回连接。它依赖宿主传入的处理函数，不引用 Runtime 或业务存储。需要连接能力时，宿主显式依赖 `toma-http1` 并使用 `Http1`、`Incoming`、`TransportStats` 和 `TransportError`。仅挂载现有 HTTP 处理器时，`toma-server` 无需该运行时依赖。

## 两种用法

- `Http1::serve_one(io, dispatch)` 接受一个由宿主取得的 Tokio 异步双向流。可以使用已受保护的连接。并发名额不足立即返回 `Busy`，随后关闭传入的流。宿主负责决定哪些连接可以进入。
- `Http1::serve_loopback(listener, stop, dispatch)` 驱动宿主绑定的本机 TCP 监听器，拒绝非回环地址。每个循环最多保留指定数量的活动连接，达到上限时暂停接收。停止信号就绪时关闭监听器，等待已接收连接在原期限内收尾。没有脱离宿主生命周期的后台任务。

参阅[本机往返示例](../../../examples/http-loopback/main.rs)和 [MCP HTTP 回环宿主](../../../examples/mcp-http/README.md)。只提供普通运行时可传入 `|request| server.handle(request)`。另行启用写入恢复时请在分派函数中按路径匹配 `/v1/writes/resume`，再调用 `handle_write_resume`。复用同一 Server、作用域解析和持久操作映射。详见[写入测试](../../../apps/toma-server/tests/writes.rs)。

## 支持范围

| 项目 | 行为 |
| --- | --- |
| 连接 | HTTP/1.1 单次请求，关闭 keep-alive。后续流水线请求不进入处理器 |
| 目标 | 使用源站形式的路径，要求单个 Host，与配置的主机和显式端口整体匹配，忽略 ASCII 大小写 |
| 请求头 | 上限 64 项。请求行与头部合计上限 16 KiB，连接解析缓冲上限 32 KiB |
| 正文 | 需要 Content-Length。拒绝 Transfer-Encoding、Trailer、Upgrade 和 Expect。处理器另检查 JSON、内容类型和正文上限 |
| 配额 | 每个适配器允许 1 至 4096 个连接名额。总时限大于零且不超过 300 秒，覆盖读取、异步处理和响应写出 |
| 统计 | accepted 统计已接收连接，failed 统计连接处理返回错误的次数。正常发送 HTTP 401 等业务拒绝不计为连接故障 |

Hyper 先解析报文。语法错误可能由解析器直接拒绝或断开。其余不支持的报文在业务处理前返回 400。宿主不应依赖底层解析错误的响应体或透传底层错误详情。超时依赖异步代码主动让出执行权，不能中断同步阻塞操作。客户端断开、处理超时或停止监听都不保证业务操作已撤销。

## 边界

回环地址仍可被本机其他进程访问。Host 检查仅约束目标，每次请求仍需要[宿主认证与授权](../../../apps/toma-server/README.md)。本组件没有默认监听地址、TLS 终止、反向代理信任配置或外部身份源。生产环境应由宿主选择受保护的传输。未验证 HTTP/2、gRPC 或外部网络部署。
