# Ollama 纯文本适配器

通过 `toma_ollama::Ollama::new("model-id", 512)?` 构造，可接着调用 [`.with_base_url(...)?`](../README.md) 绑定受信接口前缀，再传给 `Runtime::new` 或登记为模型别名。使用非流式请求，关闭思考输出，设置 num_predict。默认连接 IPv4 回环端口 11434。宿主仍需确认本地服务和模型的数据处理方式，回环地址无法约束服务后续是否访问云端。

只支持文本问答。工具、流式、多模态和无法无损转换的历史均不支持。请求约束与使用边界见[共用传输](../text/README.md)。

执行 `cargo test --locked -p toma-ollama`，测试只构造请求并解析固定响应，不发送任何网络请求。尚未验证真实模型、令牌消耗和服务可用性。协议依据为 [Ollama Chat](https://docs.ollama.com/api/chat) 与 [num_predict](https://docs.ollama.com/modelfile)。
