# 用 Node.js 验证 Rust gRPC 单次运行

在仓库根目录用 Node.js 20 及以上版本执行以下命令。需要稳定版 Rust 和绑定本机临时端口的权限，无需 npm 安装、模型账号或外部服务。

```bash
node examples/grpc-interop/run.mjs
```

[客户端](run.mjs)先独立校验 [RunRequest 和 RunResponse](../../integrations/communication/grpc/proto/toma/v1/agent.proto) 的固定字节，再通过 Cargo 编译并启动[一次性 Rust 宿主](main.rs)。双方通过私有管道传递一次性令牌，随后在同一条 HTTP/2 回环连接上调用 Agent。宿主只监听 127.0.0.1 的临时端口，接受一次连接后立即关闭监听。连接限时 15 秒，父进程负责回收子进程。

| 场景 | 预期结果 |
| --- | --- |
| 无效凭据、访问未导出的名称 | 尾部状态分别为 16 和 7，无业务数据 |
| 截断帧、声明长度超过 64 KiB、到期请求 | 分别为 3、8 和 4，无业务数据 |
| 取消未发完的消息 | 无效凭据探针先返回 8，客户端重置流后恢复到 16，证明共享名额已归还 |
| 多字节输入和超过单字节长度的字段 | 同一连接继续使用，尾部状态为 0，交付原始文本，执行两步 |

只需验证固定字节时运行 `node examples/grpc-interop/run.mjs --vectors-only`。该模式不会编译 Rust 或创建连接。

此示例只实现本次需要的两个 Protobuf 消息，使用 Node.js 内置 HTTP/2 模块和明文回环连接。未验证第三方 gRPC SDK、TLS、远程代理或生产服务。取消等待不能撤销已执行的操作。
