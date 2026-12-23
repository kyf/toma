# 隔离执行

固定策略将 21 送进 Wasmtime，在独立 Store 中执行整数倍增后交付 42。

从仓库根目录运行 `cargo run --locked -p toma-wasmtime --example sandbox-agent`。参见[示例源码](main.rs)。
