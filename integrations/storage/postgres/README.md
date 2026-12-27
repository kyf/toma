# PostgreSQL 后端验收入口

此目录预留给 PostgreSQL 适配器，尚无可用驱动或数据库验收结果。实现 RunStore 后先复用[公共写入契约](../../../tests/compatibility/README.md)，用隔离测试库的两条独立连接确认修订竞争、失败回滚和跨连接可见性。

数据库适配器还需补充真实事务中断、连接重开、未知提交结果核对和损坏记录保护。不得把内存或 SQLite 通过的结果标成 PostgreSQL 已通过。交付范围见[路线图](../../../docs/roadmap/README.md)。
