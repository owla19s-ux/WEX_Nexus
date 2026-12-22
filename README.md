# WEX_Nexus

**已有 Rust 本机只读原型。** 当前从两个合成目录读取同名计划。真实 WEX-SP 和通用汇总尚未接入。

**当前处于设计和接口研究阶段。** 仓库还没有可运行的服务。第一项验证是从独立客户端只读查询 WEX-SP，再把结果交给通用汇总工具。

- [接续工作与验收清单](docs/research/HANDOFF.md)
- [设计意图与第一轮验证 v0.3](docs/WEX_Nexus-design-intent.md)
- [首轮研究：沙盘读接口、能力组合与实例生命周期](docs/research/first-integration.md)

WEX_1 先提供网页交互空间。WEX-SP 保持独立，负责实验计算、队列和恢复。Nexus 不依赖完整 WEX 启动。DSH 仅供机制研究，不引入其源码、运行时或插件格式。

## 运行只读原型

从仓库根目录执行。需要 Rust 和 Python 3.9+，Python 仅用于测试和示例令牌生成。

```sh
cargo build --locked
python3 tests/readonly.py -v
export NEXUS_OWNER="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
export NEXUS_VIEWER="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
cargo run --locked
```

服务打印随机分配的回环地址。保留该进程，在持有查看者令牌的终端将 BASE 设为打印的地址，执行
`curl -H "Authorization: Bearer $NEXUS_VIEWER" "$BASE/research-status/run-01"`。
请勿提交令牌。两种会话都能读 run-01，仅 OWNER 可读 run-02。两者都没有写入口。更换令牌需重启。

服务端从可信目录 NEXUS_FIXTURES（默认 fixtures）读取 a/layout.json 与 b/layout.json。
只接受登记的运行引用。未认证返回 401，无权返回 403，未知引用返回 404，身份不符返回 409，格式错误返回 502，读取失败返回 503。
样例中的 source 与 id 只用于发现错放，无法识别完整复制或伪造的数据。仅用于小型、可信的合成样例。
