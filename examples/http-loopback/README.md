# 本机 HTTP/1.1 端到端验收

在允许绑定本机回环地址的环境中，从仓库根目录运行

```bash
cargo run --locked -p toma-server --example http-loopback
```

[示例](main.rs)让操作系统在 `127.0.0.1` 分配一个临时端口。客户端与服务端在同一个进程内，通过两条 TCP 连接发送 HTTP 报文，使用本地 Echo 模型。第一条请求的凭据无效，应返回 401。第二条请求使用演示凭据，应返回 200、输出 `ticket-7` 和两步执行记录。处理器在第二次响应发出前触发停机，等待监听器进入收尾流程后再返回结果。客户端仍需读到完整响应，并检查缓存策略和追踪头，随后程序退出。

预期最后一行为 `loopback=2 denied=401 run=200 stopped=true`。示例只在运行期间占用本机端口，既不需要外部服务，也不应使用真实凭据。

## 复验与接入

- `cargo test --locked -p toma-http1` 使用内存字节流验证报文边界、超时和连接名额。内存字节流经过同一个 HTTP 解析器。
- `cargo test --locked -p toma-server --test writes http1_only_resumes` 验证同一已批准操作经两次恢复只写入一张跟进单，并验证未挂载和未认证路径。
- 宿主已有 HTTP 框架时，可以继续[直接挂载](../../apps/toma-server/hosting.md)。需要接收字节流时参阅[连接适配器](../../integrations/communication/http1/README.md)。
