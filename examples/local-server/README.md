# 从宿主进程启动本机 Agent

在仓库根目录执行

```bash
python3 examples/local-server/run.py
```

[Python 宿主](run.py)用 Cargo 构建本地程序并从构建结果找到可执行文件。它每次生成新的临时凭据，通过私有标准输入管道发送授权，等待子进程准备就绪，调用一次 HTTP 接口，最后关闭管道并等待进程退出。只使用 Python 标准库、[示例 TOML](../hello-agent/agent.toml) 和 Rust Echo 模型，不需要外部模型或账户。

成功时输出 `local-server ready=true output=hello steps=2 stopped=true`。该示例演示任意宿主通过进程管道和 HTTP 接入，未提供 Python SDK。详见[启动协议、限制与失败处理](../../apps/toma-local-server/README.md)。
