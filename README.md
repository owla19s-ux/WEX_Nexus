# WEX_Nexus

WEX_Nexus 是以能力契约为核心的 Rust 服务端。目标是让用户复用、组合和替换获准的能力，由服务端管理依赖与执行边界。

**接手 AI 先读 [AGENTS.md](AGENTS.md)，再读[当前实现与下一步验收](docs/research/HANDOFF.md)。** 本页用于查运行配置、协议和兼容测试。

当前本机只读服务和 WEX_1 网页工作空间可并排观察 WEX-SP、合成计划和独立计数来源。SP 另支持单计划队列和局部窗口。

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

### 网页对照

在服务所在电脑打开启动时打印的 http://127.0.0.1 随机端口地址。网页资源编入二进制，无需单独启动前端。修改 web/ 后重新构建。可在启动前用本机密码管理器生成两个不同的 32 位以上字母数字令牌，分别设置上述环境变量。若使用示例随机生成方式，可在同一私密终端、启动服务前用 `printenv NEXUS_VIEWER` 查看令牌，请勿分享终端输出。

在页面输入会话令牌。默认配置下 VIEWER 只看第一项，OWNER 可并排查看两项。每张卡片标明来源和读取时间，可单独刷新。各项独立采样，没有跨来源一致性保证。撤权在下次查询时生效，已显示的页面不会收到推送。断开或重新载入页面后需要再次输入令牌。网页不写浏览器存储。请勿在共享电脑保存密码。

WEX-SP 模式下展开“查看局部批次”，输入从 0 开始的算例序号并点击“查询批次”。结果只描述所在批次。改变序号会清除上次的局部结果，刷新计划时会收起批次。合成文件模式没有该入口。

### 保存和复用对照

登录后勾选要看的运行，点击“保存对照”下载 JSON 文件。默认计数视图的文件只含格式版本和所选运行引用，例如 `{"format":"wex-progress-v1","runs":["run-02"]}`。它不含令牌、路径、统计结果或授权。文件可能暴露运行编号，请按需保管。

“载入对照”只在浏览器本地解析文件（上限 4 KiB）。网页重新获取授权列表，只读取当前可见的引用。不同服务可将相同编号登记到不同来源，载入后请核对卡片上的来源。要查看全部已授权运行，点击“显示全部”。“刷新全部”保留当前选择并重新核权，单卡刷新只查询该项。

### 跨来源对照

保留上面的会话变量，在仓库根目录运行以下命令。使用 OWNER 连接，选择“跨来源进度说明”，即可用同一组合观察两份合成计划和一份独立计数。第三项没有归档数据，页面会显示“归档状态未知”。

```sh
NEXUS_RUNS="$PWD/fixtures/runs.json" cargo run --locked
```

[NEXUS_RUNS 示例](fixtures/runs.json) 是启动时读取的本机 JSON 数组。须使用普通文件，含空白最多 1 MiB。省略变量时沿用原来的 a、b 两项。每项需要唯一运行引用 id（run- 加数字，最长 48 字符）、来源名 source、目录 directory、类型 provider 和 owner_only。相对目录从 NEXUS_FIXTURES（默认 fixtures）解析，也可使用绝对目录。NEXUS_ACCESS 的 directory 可按代次覆盖登记目录。run-02 保持仅 OWNER 可用。登记表、目录与授权文件只交由可信本机管理员维护。

| provider | 读取内容 |
|---|---|
| fixture | layout.json 合成计划 |
| counts | [counts.json](fixtures/c/counts.json) 整体计数 |
| wex-sp | 同一台机器上的 wex-runtime 查询 layout |

服务启动时将每条运行记录绑定到本机已注册的提供方。能力发现、权限过滤与执行共用该提供方的操作表。未配置 NEXUS_SP_BIN 时不注册 wex-sp，登记表引用未注册名称会使启动失败。提供方由 Rust 代码注册，配置文件只能选择已有名称。

运行时为每种已使用的提供方登记一个独立的 `provider/<名称>` 服务，OWNER 可在 `/runtime/services` 查看。服务撤回后，能力发现跳过对应运行，其他来源继续可用。已授权的直接查询返回 `503 provider_unavailable`。执行前和提交结果前均核对服务实例，同名重建也会使旧租约失效。这里的状态仅表示进程内适配器可用，不检测外部程序或文件。当前没有 HTTP 装卸入口。

**按本地文件启停提供方**　可将 `NEXUS_ENABLED_PROVIDERS` 设置为可信本地 JSON 文件路径。例如使用上面的混合登记表时，写入 `["counts"]` 仅启用计数来源，写入 `["fixture","counts"]` 恢复两类来源，`[]` 停用全部。未设置变量时默认启用所有登记来源。文件只能列出启动时运行登记表使用的提供方，不能重复。启停不会修改授权、执行程序路径或运行登记。

启动时文件无效会阻止监听。运行中约每 500 毫秒检查一次普通文件（最大 1 MiB），请在同目录写好后原子替换。读取或校验失败会保留上一版，OWNER 可在 `/runtime/services` 查看 `provider_reload`，取值与 `composition_reload` 相同。两次检查之间的短暂变更可能不会被观察到。若要重启同名服务，请先确认停用生效再重新启用。在途调用不会被强制终止，过期结果返回 409。

接入真实 SP 时复制登记表示例到私有目录，将第一项改为 wex-sp，directory 指向已核对的 SP 目录，按下文设置 NEXUS_SP_BIN、NEXUS_FIXTURES 和来源标记。其余项仍可用文件。两类输入文件限 64 KiB。

`GET /read-counts/run-03` 返回状态中的 source、scope、read_at_ms、finished 和 counts。独立文件要求 scope 为 whole，counts 严格包含 total、completed、failed、interrupted 四个非负整数。completed 只统计成功项。终态之和不可超过总数。finished 可省略，读取时为 null。局部范围、缺字段或计数冲突返回 502，来源错配返回 409。

### 在网页编排只读组合

连接后先选择运行，再展开“编排只读组合”。从运行引用开始，依次选择读取方式、汇总和可选的文字说明。每个格子显示输入、输出和下一步可选动作。匹配数量按已选运行的权限和类型计算，不代表来源在线。

- 调整草稿不会发出查询。修改上游会清空后续选择，“还原草稿”恢复当前查看方式。刷新全部、重新选择运行或断开会话会清除未保存的编辑。
- 步骤与已有组合完全匹配时，可点击“应用并读取”。页面重新发现获准的组合，然后查询兼容的运行。需要保存运行选择时，使用“保存对照”。
- 新组合可点击“导出组合定义”下载 wex-composition.json。文件是仅含一条定义的 JSON 数组，不记录凭证、路径或运行编号。要保留原有组合，请将数组内的对象加入本机配置副本，检查编号唯一后设置 NEXUS_COMPOSITIONS 并重启。直接指定导出文件会替换整个组合列表。

服务端在 /capabilities 的 steps_by_run 中按运行返回可用步骤及其类型、所需动作权限和能否作为终点。草稿只在浏览器编辑，服务端执行入口仅接受已登记的组合编号和运行引用。

### 只读组合

登录后在“查看方式”选择“进度说明”或“失败与中断”。每张卡片只读取一次计划，在同一次读取上汇总和生成文字。没有失败或中断记录时仍可能有尚无终态的项。是否已归档沿用上游标记。

服务默认内置 [compositions.json](compositions.json)。可将 NEXUS_COMPOSITIONS 设为本机普通 JSON 文件路径（含空白最多 1 MiB，关闭热重载时也适用），重启后以该文件替换默认列表。空数组关闭命名组合，原有 /progress 仍可用。每项包含唯一 id（1 到 48 个小写英文字母、数字或连字符）、显示名称 label 和顺序固定的 steps。第一步 read-counts 适用于三类来源，旧版 research-status 仅适用于计划。两者均输出整体计数。summarize 将计数转为摘要，describe 或 exceptions 可把摘要转为说明。启动时按步骤输入输出类型检查，拒绝类型错接、循环和递归引用。未知步骤、额外字段和重复编号会使启动失败。组合不能包含命令、路径或令牌。

**复用已登记的组合**　下面两条说明共用同一个摘要定义。将整个数组保存为 `NEXUS_COMPOSITIONS` 指向的文件即可分别请求 `/compositions/brief/run-01` 和 `/compositions/alerts/run-01`。

```json
[
  {"id":"summary","label":"整体摘要","steps":["read-counts","summarize"]},
  {"id":"brief","label":"进度说明","steps":[{"use":"summary"},"describe"]},
  {"id":"alerts","label":"异常说明","steps":[{"use":"summary"},"exceptions"]}
]
```

引用只能出现在第一步，目标必须在同一份配置中，定义顺序不限，最多连续引用 16 层。加载时展开并检查整条链，缺失目标、循环和类型不匹配都会拒绝整份配置。发现与执行均按展开后的全部步骤鉴权。引用组合的发现信息与成功回执中，`uses` 从直接引用列到最内层，`steps` 为展开后的步骤。上游显示名或引用链变化会刷新依赖组合版本。每次调用只读取当前运行一次，不同请求之间不共享结果。

**同一次调用汇合多个分支**　在上面的数组中追加以下定义，调用 `GET /compositions/report/run-01` 即可同时取得两种说明。

```json
{"id":"report","label":"综合报告","steps":[{"join":["brief","alerts"]}]}
```

`join` 必须是唯一指令，引用 2 到 16 个不同的文本组合。各分支须有相同的读取步骤，线性分支经过 summarize，最后执行 describe 或 exceptions。服务端按所有分支的权限进行发现和调用校验。每次请求只读取一次、计算一次摘要，再依次生成各分支的文本。响应中的 `status.summary` 是共享摘要，`status.branches` 按组合 ID 返回文本。发现信息及回执中的 `steps` 表示共享步骤，`branches` 列出各分支末步。分支定义换代会刷新汇合组合版本，改变分支集合或末步需使用新组合 ID。当前不支持跨运行汇合或嵌套 join。

### 组织方式

服务端通过 [组织策略注册表](src/composition/organization.rs) 选择执行方式。原有步骤链和 `use` 对应 `linear`，原有 `join` 语法仍有效。下面两项可同时加入上文定义了 `brief`、`alerts` 的配置数组。它们复用同一组能力，分别生成分支结果和有序文本。

```json
[
  {"id":"details","label":"分项","steps":[{"organize":"join","inputs":["brief","alerts"]}]},
  {"id":"digest","label":"简报","steps":[{"organize":"report","inputs":["alerts","brief"]}]}
]
```

访问 `/compositions/digest/run-01`，`status.description` 会先列异常再列进度。report 接受 1 到 16 个不重复的文本组合，读取步骤须一致。join 不区分输入顺序。更换策略或修改 report 输入顺序需使用新的组合 ID。发现信息中的 `organization` 标明策略，非线性组合还在发现信息和回执中返回 `inputs` 与 `organization`。

**复用报告**　`report` 输出一段文本，可继续作为其他 report 或 join 的输入。例如将下面的定义追加到含有 digest 和 brief 的数组中，调用 `/invoke/composition.bundle/1/run-01`，可同时获得完整报告和单独的进度说明。

```json
{"id":"bundle","label":"报告与进度","steps":[{"join":["digest","brief"]}]}
```

**核对依赖**　`/capabilities/all` 的组合条目、方案预检、审批详情与调用回执共用 `composition.dependencies`。它按组合 ID 列出该次调用涉及的子项，包含显示名、修订号、组织策略和展开步骤。无子项时省略。共享子项只列一次，不能据此推断只使用一次。

例如从 bundle 的 `inputs` 找到 digest，再读 `dependencies.digest.inputs` 确认报告内部的文本顺序。线性引用从根的 `uses` 首项开始，按子项的 `use` 逐层追踪。不要用对象键顺序推断执行顺序。核对历史回执时使用其自带的修订信息，避免混入当前目录的配置。

目录和回执中 `branches.digest` 为 `report`。各层复用同一次读取和摘要，按所有输入检查权限。任一内层配方换代会刷新依赖它的外层版本。加载时按依赖顺序编译，支持前向引用。组织策略最多嵌套 8 层，每个顶层组合展开后最多 128 个节点，包含根节点和线性输入，共享输入按出现次数计。循环、缺失输入、混用不同读取步骤、超限均拒绝加载。join 返回分支映射，不能作为文本输入。


当前策略为进程内可信 Rust 函数，配置只引用已注册名称。策略在读取和汇总后运行，共用本次请求的摘要。核心检查全部分支权限并核对版本。暂不支持外部代码热加载、任意嵌套组织、跨来源调度或对策略代码的强制中断。

**可选热重载**　启动时同时设置 `NEXUS_COMPOSITIONS` 和 `NEXUS_RELOAD_COMPOSITIONS=1`。默认关闭。服务每隔约 500 毫秒检查指定的本地普通文件（最多 1 MiB）。先写同目录临时文件，再原子替换，避免把写入中的有效片段当成完整列表。首次加载无效会阻止启动。运行中读取或校验失败则保留上一版，修复后自动恢复。查看服务端标准错误日志确认更新，重新请求 `/capabilities` 获取新列表。

同一进程内可增删组合、修改显示名。已发布过的 ID 即使删除后再加入，也要保持原步骤，改步骤请用新 ID。重启后不保留 ID 历史。仅改变 JSON 排版或组合排列不会换代。在途请求使用的组合被修改或移除时返回 `409 stale_response`，删除后同名恢复也会使旧请求失效。持续登记且定义未变的组合和普通进度查询不受其他组合更新影响。

能力发现先读取授权配置，再从同一份运行时快照获取运行、命名组合和提供者。等待读取授权时已经完成的组合更新会反映在这次发现结果中。已提交方案仍按原审批快照复核，不会自动改用新配方。

有 progress 和对应读取权限的客户端可从 `GET /capabilities` 的 compositions 查看定义，使用 `GET /compositions/brief/run-01` 等路径调用。跨来源示例为 `GET /compositions/overview/run-03`。使用相同的会话、来源、代次与撤权检查。组合返回值沿用进度结构，生成的文字在 status.description。

命名组合的对照文件使用 wex-progress-v2，另存组合编号与步骤。载入时只匹配本机已登记定义，文件内容不会直接执行。缺少组合或步骤有变时，需重新选择查看方式。原有 v1 文件继续使用计数视图。

### 直接查询

服务打印随机分配的回环地址。保留该进程，在持有查看者令牌的终端将 BASE 设为打印的地址，执行
`curl -H "Authorization: Bearer $NEXUS_VIEWER" "$BASE/research-status/run-01"`。
请勿提交令牌。两种会话都能读 run-01，仅 OWNER 可读 run-02。两者都没有写入口。更换令牌需重启。

OWNER 可用 `GET /runtime/services` 查看进程内服务。每项列出直接依赖 `needs`、状态 `ready`、`waiting` 或 `failed`，以及等待中的依赖 `missing`。接口只核对 OWNER 会话，不读取运行授权文件，不返回运行数据、配置路径或工厂报错原文，也不探测 SP。VIEWER 请求返回 403。

`composition_reload` 表示本地组合文件的监听状态。默认是 `disabled`，启用后首次加载成功或最近一次检查通过为 `healthy`。若出现 `rejected`，检查文件是否可读、定义是否有效，以及是否复用了步骤不同的 ID。此时旧目录仍可用，修复后自动恢复。若出现 `stopped`，监听任务已退出，检查服务日志并重启。状态不代表外部数据源在线。

组合、提供者和计算实现的监听共用 `delayed` 状态。单次检查（含工作线程排队、读取和应用）超过 2 秒时显示该状态。服务继续使用当前已发布的配置，等待本次检查结束后再轮询，不会并发启动第二次检查。检查结束后根据结果显示 `healthy` 或 `rejected`。若持续延迟，请检查本机文件系统。

### 按契约发现与调用

`GET /capabilities` 的 `contracts_by_run` 按运行列出标准能力 `progress.summary`，`GET /capabilities/advanced` 还会列出有权读取的 `progress.counts`。没有可见契约的运行不会出现在该字段中。层级只控制新目录的展示，原有动作和组合字段不变。

每项包含 `description`（契约名、版本、领域、标题、输入输出类型名及层级）、`permission`、`effect` 和 `request`。客户端使用同一服务的相对路径和代次头，另行附上当前会话的 Authorization。例如：

```http
GET /invoke/progress.summary/1/run-01 HTTP/1.1
Authorization: Bearer <session>
X-Nexus-Generation: static
X-Nexus-Binding: <binding-from-catalog>
```

`X-Nexus-Binding` 是目录返回的不透明实例标识，覆盖数据提供者和计算实现。请用条目给出的值替换示例中的占位符。提供者卸载再恢复、计算实现切换再切回或服务重启后，旧标识均会失效。其他数据提供者的独立重载不影响本项。标识不授予访问权限。

直接读取为兼容旧客户端允许省略此头，此时按请求到达时的实例执行。方案预检和提交要求每一项携带目录给出的完整请求头，缺少实例标识返回 400。携带旧标识访问已恢复的能力返回 409，需重新发现、核对并重新申请。不要通过删除请求头重试过期调用。

输入 PopulationReading 由服务端从指定运行读取，客户端不传文件路径或数据正文。结果格式与 `/progress`、`/read-counts` 对应。版本不存在返回 404，撤权返回 403，所传代次不匹配返回 409。目录不授予执行权限，也不保证数据源当前在线。

### 进度计算实现的在线替代

可将 `NEXUS_PRIMARY_ENABLED` 设为本机 JSON 文件路径，文件内容只能是布尔值。默认启用主实现。写入 `false` 并等待服务端加载后，新请求按契约优先级使用备用的直接计算实现。写回 `true` 恢复主实现。启动时无效配置会阻止启动，运行中无效配置保留上次有效值。OWNER 通过 `GET /runtime/services` 查看 `primary_reload` 和 `primary_enabled`。

适用于 `progress.summary`、`progress.counts`、对应的普通读取路径和命名组合的摘要步骤。两种实现使用相同的已授权输入，切换不会改变数据目录、运行或权限。实际切换使相关在途读取和待执行方案失效，切回后也需重新申请。同值重写不换代。命名组合将同一次读取生成的摘要交给配方处理描述和分支，计算失败不会转交备用实现重跑。

### 从能力目录选择调用方式

三个能力目录都返回当前身份的 `invocation`。接入客户端先读这个字段，再从 `/capabilities/all` 的 `contracts_by_run` 选取请求。

- `direct` 为 true 时可以按条目的 `request` 直接调用。PLANNER 的值为 false，条目中的 GET 请求只能作为方案内容。仅支持旧式查询、没有可提交契约的运行对 PLANNER 隐藏。标准视图仍保留只提供进阶契约的运行。
- `validate` 给出预检的 `method` 和 `path`。`max_calls` 和 `max_bytes` 分别限制请求项数和整个 JSON 正文的字节数。
- `batch` 为 null 表示未启用审批执行。启用后按 `prepare` 提交，将返回的 id 替换到 `status`、`cancel` 和 `execute` 路径的 `{id}` 中。各入口都带 HTTP 方法。`approval_required` 适用于批次执行。`ttl_seconds`、`timeout_seconds`、`max_pending` 分别为方案有效期、单批执行时限和该身份待执行方案上限。

目录仅说明当前可用的调用方式。仍须逐项通过预检和执行时的授权校验。审批端的独立凭证与确认步骤见下文。

### 组合契约和批量预检

`GET /capabilities/all` 在 `contracts_by_run` 同时列出已授权的基础、进阶和命名组合能力。组合使用 `composition.<id>` 名称和版本 1。例如 `GET /invoke/composition.overview/1/run-01` 与原有组合接口共用授权、执行和响应校验。调用时保留目录给出的代次和组合修订头。组合条目的 `permissions` 包含展开步骤所需的权限。

每个契约条目的 `permission_sets` 列出在当前运行上已获准、足以调用该能力的最小权限组合。外层任选一组，组内权限全部需要。例如进度摘要可使用 `["progress","read-counts"]` 或 `["progress","research-status"]`。如果仅获准第一种，目录只列第一种。命名组合按配方指定的读取步骤展开，不能随意替换。原有 `permission` 表示入口动作，不能单凭它判定可调用性。

审批端的 `GET /plans/{id}/review` 还返回 `permission_sets_by_run`。每个运行独立列出覆盖该运行全部调用的最小权限组合。重复调用不增加权限，原始次数和顺序保留在 `calls` 中。例如同时请求进度摘要和完整计数，已有的计数权限可满足摘要的读取要求，不必额外授予研究状态权限。审批不会创建或扩大授权。

将目录条目的 `request` 对象按计划顺序放进 `calls` 数组，使用本次会话的 Authorization 头向 `POST /plans/validate` 提交 application/json。下面是未启用动态授权时的单项示例。

```json
{"calls":[{"method":"GET","path":"/invoke/progress.summary/1/run-01","headers":{"X-Nexus-Generation":"static","X-Nexus-Binding":"<binding-from-catalog>"}}]}
```

预检和提交申请（`/plans/validate`、`/plans/prepare`）都要求恰好一个 `Content-Type: application/json`，可带合法参数。缺失、重复或格式错误返回 `415 expected_json`，不保存申请。一次接受 1 到 32 项，正文最多 32 KiB。任何一项不可见或不可用返回 403，版本头不匹配返回 409，不返回部分结果。成功时 `calls` 为服务端重新生成的完整条目，保留顺序和重复项。`executed` 和 `authorization_granted` 均为 false。预检不读取业务数据、不启动外部程序、不保存方案，也不代表用户已批准或保证后续调用成功。实际调用仍逐项重新鉴权。

所有 `POST /plans/…` 接口开始读取正文后，须在 2 秒截止前接收完整正文，包括分块传输的结束块。恰好在截止时收到最后一块也算超时。超时返回 `408 plan_body_timeout`，该请求不创建、批准、拒绝、撤回或消耗方案，也不占用执行名额。原方案仍按原期限到期。此限制独立于批次执行时限。HTTP/1.1 客户端收到带 `Connection: close` 的错误响应后，应为下一次请求建立新连接。服务可能在读取完整正文前拒绝请求。请勿自动重发执行请求。

同一会话可用 `GET /capabilities` 获取 runs 和 actions。runs 只列出本次授权的运行，actions 是获准动作的并集，actions_by_run 按运行列出获准动作。判断单项权限时使用 actions_by_run。providers 和 compositions_by_run 按可见运行列出来源类型和兼容组合。compositions 中的 signatures 按步骤声明输入、输出和所需权限。组合目录服务离线时，仍列出已授权的运行、操作和基础步骤，命名组合列表为空。已获运行访问权限的组合调用此时返回 503，目录恢复后重新发现即可。运行登记服务离线时，发现接口返回 503。发现过程不启动 SP，也不保证目录、程序或队列此刻在线。每次实际调用仍单独鉴权。

服务端从可信目录 NEXUS_FIXTURES（默认 fixtures）读取 a/layout.json 与 b/layout.json。
只接受登记的运行引用。未认证返回 401，无权返回 403，未知引用返回 404，身份不符返回 409，格式错误返回 502，读取失败返回 503。
样例中的 source 与 id 只用于发现错放，无法识别完整复制或伪造的数据。仅用于小型、可信的合成样例。

### 独立确认与只读批量执行

默认关闭。启用时给服务端设置 NEXUS_APPROVER，可另设 NEXUS_PLANNER。各会话均用互不相同、至少 32 位的随机字母数字串。仅把 PLANNER 交给需要代拟方案的客户端。它只能按 VIEWER 的权限发现目录、预检、提交、查询和撤回自己的方案，获批后才能执行，不能直接调用读取接口。OWNER 和 VIEWER 也可以提交方案，仍保留原有直接读取权限。每种凭证对应一个身份，共享凭证的客户端之间没有隔离。

仅 APPROVER 可请求 `GET /plans/pending`。响应的 `pending` 数组按到期时间升序列出尚未批准的申请，每项仅含 `id`、`caller`、调用次数 `call_count` 和向下取整的剩余秒数 `expires_in_seconds`。列表不会提供确认值、读取业务数据或延长有效期。列表过滤已失效的授权和依赖，授权文件不可读时返回 503 并保留申请。列表只是快照，逐项审核仍需调用 review。

1. 申请方按上面的预检格式向 `POST /plans/prepare` 提交方案，得到随机 `id`。审批端可直接查阅待审列表，也可接收申请方提供的 id。
2. 审批端用 APPROVER 作为 Bearer 凭证请求 `GET /plans/{id}/review`。向用户展示服务端保存的申请身份、运行、能力、权限、顺序和重复次数。审核响应中的 `expires_in_seconds` 是当前剩余秒数，反复审核不会续期。不要仅展示申请方提供的摘要。
3. 用户同意后，审批端用同一审批凭证向 `POST /plans/{id}/approve` 发送空正文，在 `X-Nexus-Confirmation` 头携带审核响应的 `confirmation`。拒绝或撤回尚未执行的批准用 `POST /plans/{id}/reject`。审批凭证和确认值都不交给申请方。服务端验证凭证，用户交互由可信审批端负责。
4. 原申请方可通过 `GET /plans/{id}/status` 查询审批状态，响应仅含布尔字段 `approved`。放弃方案时向 `POST /plans/{id}/cancel` 发送空正文，获批后尚未进入执行的方案也可撤回。其他申请身份访问这两个接口返回 404。
5. 原申请方用原凭证向 `POST /plans/{id}/execute` 发送空正文。服务端顺序调用已确认的只读请求，成功返回有序 `results`。执行名额满时，属于当前申请方且已获批的有效期内方案返回 `429 plans_busy` 并保留，可稍后重试。未批准返回 403，已消耗、已过期或属于其他身份的方案返回 404。进入执行即消耗方案，失败或断线后需要重新申请。执行中无法撤回批准，原有运行授权仍可撤销。

审批详情的 `providers` 和 `generation_by_run` 仅列出本方案涉及的运行。审批端可用 `providers[run]` 和 `generation_by_run[run]` 核对执行回执的 `provider` 与 `generation`。同名提供者重新上线后仍须核对请求中的实例标识。

批次名额和来源进程名额分别计算。执行入口返回 `429 plans_busy` 时方案尚未消耗。已进入执行后若来源进程名额已满，返回 `503 busy`，即使没有启动新的来源进程也要重新申请。若客户端在执行中断线，不能仅凭断线判断哪些读取已经发生。

核对回执时先比较执行响应的 `plan_id` 与提交返回的 `id`，再用每项从 0 开始的 `index` 对照审核时的 `calls[index].request`。例如同一能力在第一项和第三项重复调用，对应的序号为 0 和 2。服务端根据实际契约、运行、授权代次、实例和组合修订生成 `results[index].request`，同时核对回执中的运行、提供者、授权代次、可用动作和完整组合依赖图。任一项与审批快照不符则返回 `409 stale_response`，不发布部分结果。回执不包含会话凭证或审批确认值。

直接调用已发布契约时也返回顶层 `request`，包括通过兼容路径读取进度、计数和命名组合的情况。它使用规范的 `/invoke` 路径。未发布为契约的旧式查询没有此字段。回执仅供比对，不授予重放权限，也不保证下一次读取的数据相同。

审核、批准和查询状态都会按原申请身份复核授权、契约与依赖实例，不启动业务读取。复核发现撤权或依赖失效时返回 403 或 409，并移除方案。后续请求返回 404，需重新提交。配置暂时无法读取时返回 503，有效期内可重试。查询状态不会消耗有效方案，也不保证后续执行成功。

服务端在准备方案时保存所用运行的授权条目，审批响应不含目录路径。执行前、每项打开目录前、来源调用前及每项完成后的整批复核都会检查对应条目。来源调用前的复核位于目录打开和 SP 标记校验之后，同时适用于普通查询和批次。例如，第一项打开目录前读取的授权快照若显示第二项已撤权，整批返回 409 stale_response，第一项也不会启动。即使代次未变，修改所用运行的目录、目录标识或任一角色权限也需要重新申请。其他运行的授权变动不影响该方案。仍需按规定递增代次，检查间隔内改动后又恢复原值的配置无法靠内容比较识别。

方案仅驻留内存，自提交起有效 5 分钟，重启失效。到期后服务端主动清理方案并释放所持的依赖引用，即使没有新请求也会清理。每个身份最多保留 16 份。达到上限后再次提交有效方案时，服务端只检查该申请身份的队列，回收已确认授权变化或依赖失效的方案。清理时使用同一份授权快照复核新申请，发现新申请的授权或依赖已经变化则返回 409，不分配名额。已回收的 ID 返回 404。配置暂时不可读时保留未过期方案，全部仍有效且已满时返回 429。全服务同时最多执行两批，每批最长 30 秒且受剩余有效期限制。执行中达到任一截止时间返回 `504 plan_timeout`，不返回部分回执，已消耗的方案不会恢复。批次开始前和每一项完成后复核整批目录、提供者租约和权限，发现变化即停止后续调用。单项沿用普通调用的授权与版本校验。无关配方增删不会使方案失效。所用配方被替换、移除后重新登记，或所用提供者卸载再恢复，均需重新申请。任一项失败不返回部分结果。各次读取可能观察到不同时间点的数据，已发生的读取无法回滚。

## 使用真实 WEX-SP

保持上述两个会话变量。设置 NEXUS_SP_BIN 为受信任的 wex-runtime 绝对路径，NEXUS_FIXTURES 为显式登记的本机根目录。a、b 各自是独立 SP 数据目录，包含名为 layout 的计划。登记时人工核对来源，在对应目录的 .nexus-source 文本中分别填写 alpha 和 beta。服务不创建标记，不会回退到合成数据。请勿自动为陌生目录补标记。

服务端在启动 WEX-SP 前和读取结束后分别校验 `.nexus-source`。标记须为 UTF-8 普通文件，最多 64 KiB（含空白）。来源标记、合成计划和独立计数文件每次读取限时 1 秒，共用 8 个读取名额，与授权文件的名额分开。读取超时、名额耗尽或文件类型不符返回 `503 source_unavailable`，超过大小上限返回 `502 output_limit`。标记内容不匹配返回 `409 verify_identity`。

| GET 路径 | 范围 |
| --- | --- |
| /research-status/run-01 | 整个 layout 计划 |
| /progress/run-01 | 同一计划的计数、尚无终态项数、来源、读取时间（Unix 毫秒）和上游归档标记 |
| /research-queue-status/run-01 | 仅支持 demo 队列，成员必须恰为 layout。顶层没有 submitted |
| /research-window/run-01/3 | 第四项所在批次，未提交时 batch 为 null |

换成 run-02 查询 b。所有动作沿用同一授权。CLI 同时最多 4 个进程，单次限时 5 秒，截止时或之后才收到的结果按超时处理，标准输出上限 64 KiB。超时返回 504，容量占满或程序不可用返回 503，非零退出、超量或输出不符合约定返回 502。不要把局部窗口计入全局摘要。

可选的 NEXUS_ACCESS 指向本机授权 JSON 文件，只能收紧默认权限。文件上限 1 MiB（包含空白）。每次读取和解析共限时 1 秒，包含排队和等待服务端接收结果的时间。即使后台已读完，服务端在截止时或之后才取到的授权也会被丢弃，每进程最多同时进行 8 次。超限、读取失败或格式错误时，依赖该授权的请求返回 503 `access_unavailable`，不沿用旧授权。请求被取消或超时时会尝试取消仍在排队的任务。已经阻塞的系统读取无法中断，底层读取结束才会释放名额。应使用普通本地文件并原子替换。审核读取失败不会删除申请，已进入执行的方案仍按一次性语义消耗。示例如下。

```json
{
  "run-01": {"generation": 1, "owner": true, "viewer": true},
  "run-02": {"generation": 1, "owner": true, "viewer": false}
}
```

删除条目即撤权。配置文件缺失或损坏时拒绝读取。替换来源或调整授权时递增对应 generation，并原子替换文件。服务在查询前后核对配置，拒绝跨代响应。未配置时仅有固定会话权限。

### 按动作授权

owner 和 viewer 可分别填写布尔值或动作数组。true 沿用该角色在本运行上的全部默认读取权限，false 或空数组拒绝全部操作。数组仅开放列出的动作，不能突破默认运行范围。以下配置允许查看者读计划与汇总，队列和窗口仅对 OWNER 开放。

```json
{
  "run-01": {"generation": 2, "owner": true, "viewer": ["research-status", "progress"]},
  "run-02": {"generation": 2, "owner": true, "viewer": false}
}
```

| 动作 | 授权范围 |
| --- | --- |
| research-status | 计划原始状态 |
| read-counts | 读取整体计数，显式动作数组需单独列出 |
| progress | 还需 read-counts，计划来源也可沿用 research-status。命名组合另需其第一步的权限 |
| research-queue-status | 仅 SP，队列包含计划状态，需同时允许 research-status |
| research-window | 仅 SP，可单独授权。返回批次明细和计划总量 |

成功查询响应的 actions 列出该运行当前获准的动作。刷新卡片后按新权限调整入口。重复的运行键、未知动作或错误类型会导致整份配置不可用，修复后可重新刷新。没有动作权限返回 403，当前适配器没有实现的动作返回 404。

### 关联计划与详情

`GET /capabilities` 的 `generation_by_run` 只列出当前会话可见运行的授权代次。客户端可在首次查询或调用命名组合时，将对应字符串原样填入 `X-Nexus-Generation`。收到 409 stale_response 后应重新发现并核对运行。授权代次由管理员维护，不跟踪组合目录版本。

调用命名组合时，可同时将 `/capabilities` 中 `compositions[组合名].revision` 原样传入 `X-Nexus-Composition-Revision`。该标识只用于核对组合实例，不能授予权限。其他组合更新不影响它。组合改名（修改 label）、删除后重新登记或服务重启均会刷新标识。已授权请求若携带过期或重复的标识，或将该头用于普通查询，返回 `409 stale_response`。组合已删除返回 404。省略此头仍按当前定义执行。

命名组合成功响应的顶层 `composition` 包含本次执行的 `id`、`revision` 和有序 `steps`，即使请求未指定版本也会返回。保存结果时可一并记录 `run`、`generation` 和 `composition`，避免用后来更新的目录解释旧结果。普通查询不含此字段，服务端不持久化回执。

运行查询成功响应顶层的 generation 为字符串，未配置 NEXUS_ACCESS 时取值为 static。页面将计划的 generation 原样放入队列和窗口请求的 X-Nexus-Generation 头。其他客户端也可选用此头，请勿转换成浮点数。代次不匹配时服务在调用 SP 前返回 409，页面清空该卡片并提示刷新。撤权后请求仍返回 403。该头不能替代会话令牌。

计划与详情独立读取，同一代次内的进度仍可能变化。替换来源时先撤销对应条目，核对新目录后用更高代次恢复授权。SP 调用前后均检查来源标记。

### 移动后接回原运行

服务首次成功读取后为该运行保留目录句柄。相同代次再次查询时，目录缺失返回 503，原路径被完整副本替换返回 409。原目录恢复到原位置后可继续读取。不同运行独立核对。

同一代次内，若配置的目录路径或显式 `directory_id` 与进程已绑定的目录冲突，发现目录会隐藏该运行，方案预检与执行复核返回 `409 stale_response`。此检查只使用内存中的绑定信息。若路径和标识配置都未变化，实际文件系统中的替换仍须在读取时打开目录核对。

只有省略 `directory` 才使用登记的默认目录。显式设置时必须提供本机绝对路径。填入 `null`、空字符串、相对路径或含 NUL 的路径会使整份授权文件不可用，依赖授权的请求返回 `503 access_unavailable`。修复后重新读取配置，未过期且尚未消耗的方案仍须通过原授权复核。

若原目录已迁移，先在 NEXUS_ACCESS 中移除对应授权，再由本机管理员核对新位置和标记。恢复条目时提高 generation，并把可选的 directory 设为该运行的数据目录绝对路径。例如将 run-01 的条目改为

```json
{"generation": 2, "owner": true, "viewer": true, "directory": "/data/experiments/moved-a"}
```

未指定 directory 时沿用 NEXUS_FIXTURES 下的 a 或 b。目录只由服务端配置，客户端继续使用原运行引用。路径变更未提高代次或回退到已成功读取的更低代次时会拒绝读取。

### 跨重启核对目录

可选配置 directory_id 让服务在首次查询前也能核对目录。请在确认原目录可信时执行以下本机命令，将示例路径换成实际数据目录。命令只输出标识，不启动服务，不需要会话令牌。

```sh
cargo run --locked -- --directory-id /data/experiments/moved-a
```

把输出作为字符串填入 NEXUS_ACCESS 对应条目的 directory_id 字段。保管好这份独立配置，不要和数据目录一起复制或提交。配置字段拼错、显式填入 null 或类型错误会使授权配置不可用。未填写 directory_id 时沿用进程内核对。

服务在调用 SP 前核对标识，不匹配时返回 409。原目录同卷改名后通常可沿用标识，仍需更新 directory 和 generation。跨卷迁移或恢复备份后需重新核对来源，确认后再登记新标识。不要在启动时自动生成标识覆盖旧值。

目录首次打开和读取后复核分别限时 1 秒，包含等待工作线程及从已打开的句柄获取目录标识的时间。进程内最多并行处理 8 次目录打开，超时或无空位返回 `503 source_unavailable`。超时的底层操作在结束前仍占用名额，其迟到结果不会登记为成功绑定。

Unix 使用设备号与 inode，Windows 使用卷序列号和文件索引。这些值可能随挂载变化或被文件系统重用。目录标识无法检测原目录内的文件替换、查询期间短暂调换后复原或配置回滚。每个运行成功读取后，其最高授权代次只保存在进程内。若授权配置回退到更低代次，发现目录隐藏该运行，已授权身份对旧请求的预检和批次复核返回 409。单纯发现、预检和审批不会推进代次。重启会清除记录。仅使用可信的本机目录。

## 复现 Linux 验收

SP 仓库单独检出 prototype/rust-parity 的 fb6ebab。将 SP 设置为该检出的绝对路径。从 Nexus 根目录执行以下命令。测试只在临时目录创建和推进固定的四项合成样例。

```sh
(cd "$SP" && cargo build --locked -p wex-runtime)
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --locked
python3 tests/readonly.py -v
WEX_RUNTIME="$SP/wex-server/target/debug/wex-runtime" \
WEX_GRID="$SP/docs/research/grid.json" python3 tests/runtime.py -v
```

缺少任一测试变量时真实 CLI 用例会跳过。进程故障与迟到响应替身依赖 POSIX。SQLite 重试记录只存在于隔离测试中，HTTP 服务没有写入口。


### 浏览器验收

可选测试依赖 Python Playwright 和 Chromium。安装 `python3 -m pip install playwright` 后，若 PATH 中没有 chromium，再执行 `python3 -m playwright install chromium`。从仓库根目录运行下列命令。

```sh
WEX_RUNTIME="$SP/wex-server/target/debug/wex-runtime" \
WEX_GRID="$SP/docs/research/grid.json" python3 tests/web.py -v
```

未设置 SP 测试变量时会跳过真实 CLI 验收。混合来源测试在临时目录内运行真实 SP、合成计划和独立计数，对照保存再载入后的权限和查询前后文件内容。真实 CLI 用例在临时目录核对两次开页、刷新和关闭前后的业务文件。

### 队列观察

WEX-SP 卡片中的“查询队列 demo”按需显示阻塞、失败与中断原因以及归档状态。仅支持当前 layout 是唯一成员的 demo 队列。队列和计划引用同一份进度，页面不会累加两者。未创建队列时仍可查看计划。查询时会重新核权，刷新计划后清空旧队列结果。

### Windows 原生验收

[Windows read-only acceptance](.github/workflows/windows-readonly.yml) 仅支持手动触发。工作流进入默认分支后才能从 GitHub Actions 手动运行。使用固定的 SP 提交和临时样例，不访问用户实验目录。

本地 PowerShell 也可复现。先将 $SP 设为上述 SP 检出的绝对路径，在 Nexus 根目录执行。

```powershell
Push-Location $SP
try { cargo build --locked -p wex-runtime } finally { Pop-Location }
cargo build --locked
cargo test --locked
python tests/readonly.py -v
$env:WEX_RUNTIME = (Resolve-Path "$SP/wex-server/target/debug/wex-runtime.exe").Path
$env:WEX_GRID = (Resolve-Path "$SP/docs/research/grid.json").Path
python tests/runtime.py -v Runtime.test_transaction_lock Runtime.test_rebind_moved_plan Runtime.test_live_action_scope Runtime.test_real_runtime Runtime.test_retry_in_isolation
```

锁测试只在进程退出后的测试临时目录重置 .graph-transaction.lock，检查首次读取重新创建、已有内容保留、只读拒绝和恢复。业务文件单独比对。不要对实际任务目录做上述锁操作。Linux 的 Windows 目标 cargo check 不执行这些原生断言。

[服务运行时设计与 Cordis 研究](docs/research/cordis-runtime.md) · 运行 `cargo test --locked` 验证依赖生命周期。运行记录在启动时加载，组合配置可按需启用热重载。

[能力契约与提供方替代实验](docs/research/capability-resolution.md) · 运行 `cargo test --locked --test resolution` 验证固定绑定、优先级替代及组合复用。
