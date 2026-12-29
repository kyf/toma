# 纯文本协议共用传输

[Ollama](../ollama/README.md)、[Anthropic](../anthropic/README.md)和 [Gemini](../gemini/README.md) 分别提供可选的 ModelProvider 实现。各自的构造函数绑定默认目标与正数输出上限，可按实例[设置 Base URL](../README.md)。OpenAI Chat 和 Responses 也使用这里的地址校验和客户端策略。宿主选择模型和允许发送的数据。只接受按用户、助手交替排列并以用户输入结尾的纯文本历史，拒绝工具声明、工具记录、空白消息、非文本结果与不完整回复。

HTTPS 目标和本机回环目标分开构造客户端。禁用系统代理、重定向和自动重试。超时 60 秒，完整响应体限制为 4 MiB。凭据只放在标记为敏感的请求头，不进入查询参数或请求 JSON。出错不返回远端原文。宿主仍需保护内存、日志和凭据来源。

运行 `cargo test --locked -p toma-text-transport -p toma-ollama -p toma-anthropic -p toma-gemini`。全程使用固定样本，不需要真实模型服务。当前没有针对这些服务验证实际分词、计费、流式或工具协议。
