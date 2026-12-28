# 验证 Rust gRPC 单次运行与邮箱

## Node.js 独立报文实现

在仓库根目录用 Node.js 20 及以上版本执行以下命令。需要稳定版 Rust 和绑定本机临时端口的权限，无需 npm 安装、模型账号或外部服务。

```bash
node examples/grpc-interop/run.mjs
```

[客户端](run.mjs)先独立校验 [运行与邮箱消息](../../integrations/communication/grpc/proto/toma/v1/agent.proto) 的固定字节，再通过 Cargo 编译并启动[一次性 Rust 宿主](main.rs)。双方通过私有管道传递一次性令牌，随后在同一条 HTTP/2 回环连接上调用 Agent 和邮箱。宿主只监听 127.0.0.1 的临时端口，接受一次连接后立即关闭监听。连接限时 15 秒，父进程负责回收子进程。

| 场景 | 预期结果 |
| --- | --- |
| 无效凭据、访问未导出的名称 | 尾部状态分别为 16 和 7，无业务数据 |
| 截断帧、声明长度超过 64 KiB、到期请求 | 分别为 3、8 和 4，无业务数据 |
| 取消未发完的消息 | 无效凭据探针先返回 8，客户端重置流后恢复到 16，证明共享名额已归还 |
| 多字节输入和超过单字节长度的字段 | 同一连接继续使用，尾部状态为 0，交付原始文本，执行两步 |
| 邮箱别名与权限 | 仅导出 tickets。使用内部地址 support 或 Agent 别名 desk 返回 7 |
| 首次邮箱调用 | 回复包含请求 ID 1、回复 ID 2 和带前缀的多字节原文。重复回复被拒绝 |
| 收件后重置流 | 确认收件再发出 RST_STREAM。运行入口观察到名额占用，收件端发现取消，迟到回复失败，同连接可再次请求邮箱 |

只需验证固定字节时运行 `node examples/grpc-interop/run.mjs --vectors-only`。固定样本包含超过 JavaScript 安全整数范围的 uint64、空回复、错误 ID 顺序、非法 UTF-8 和截断长度。该模式不会编译 Rust 或创建连接。

此示例只实现本次需要的 Protobuf 字段，使用 Node.js 内置 HTTP/2 模块和明文回环连接。两个场景都未接入 TLS、远程代理或生产服务。取消等待不能撤销已执行的操作。

## 从协议生成 Python 客户端

用 Python 3.12 创建独立环境，安装[示例依赖](requirements.txt)。首次准备需要可用的软件包源或本地 wheel 缓存。Rust 业务应用和 Node.js 场景都不依赖这些包。

```bash
python3 -m venv target/grpc-python
target/grpc-python/bin/python -m pip install --only-binary=:all: -r examples/grpc-interop/requirements.txt
target/grpc-python/bin/python examples/grpc-interop/run.py
```

[Python 验收程序](run.py)用 grpcio-tools 编译仓库里的 agent.proto，生成文件只保存在本次临时目录。通过生成的 AgentStub 和 MailboxStub 调用同一个 Rust 子进程。连接只允许本机回环，禁用 HTTP 代理和自动重试。身份令牌由父进程随机生成，经管道交给 Rust，再作为调用元数据传递。

- 正常调用核对 JSON 输出、实际步骤、工单文本和请求回复 ID。使用 SDK 的错误类型校验无效凭据、未导出的邮箱、空正文和并发上限。
- 收件后由调用方主动取消，再单独验证 1 秒时限到期。客户端和宿主可能先后观察到超时，收件端须拒绝迟到回复。两次均以无效身份试探共享名额是否已释放，最后在原连接上再次成功请求。
- 该示例不发布 Python 包，也不对未知执行结果自动重试。它验证 grpcio 的调用兼容性，不代表跨主机身份、传输加密或多语言 SDK 已完成。
