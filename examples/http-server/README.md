# HTTP 与 Embedded 共用实例池

执行 `cargo run --locked -p toma-server --example http-server`，会在内存中创建一次带测试身份的 HTTP 请求。预期输出 `{"output":"ticket-7","steps":2}`。不启动外部服务。

[示例代码](main.rs)仅在宿主中注册一个模板和一个别名。参见[身份、资源和接入边界](../../apps/toma-server/README.md)及[对照测试](../../apps/toma-server/tests/http.rs)。
