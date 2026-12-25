# tqsdk-ctp2 系统设计

[返回使用示例](README.md) · [账户与回报](#账户与回报) · [持仓与权益](#持仓与权益) · [行情接入](#行情接入) · [多源行情聚合](#多源行情聚合) · [刷新与流控](#刷新与流控) · [构建与验证](#构建与验证)

`TqCtp2` 负责柜台交易、持仓与资金。`TqCtpMd` 管理一条独立行情连接。`TqMdGroup` 将多路行情按合约聚合，向策略提供持续更新的 `Depth`。三者可在同一个 `TqApi` 实例中组合使用，交易账户与行情来源分别选择。

接口依赖 TqSdk 3.10.6、ctp2rs 0.2.1-alpha.1 和 CTP 6.7.13。

## 模块与数据流

Rust 源码采用单 crate 布局。[lib.rs](src/lib.rs) 注册 PyO3 扩展并管理账户会话，[common.rs](src/common.rs) 提供连接配置、编码转换、时钟和流目录管理。

- [market](src/market/mod.rs) 管理行情连接和订退。[hub.rs](src/market/hub.rs) 负责路由和快照，[group.rs](src/market/group.rs) 负责聚合，[time.rs](src/market/time.rs) 和 [stats.rs](src/market/stats.rs) 分别处理时间与统计。
- [trader](src/trader/mod.rs) 管理交易登录和事件循环。[queries.rs](src/trader/queries.rs) 集中处理柜台查询与流控，[valuation.rs](src/trader/valuation.rs) 接收天勤和 CTP 的价格并更新估值。跨模块的交易回放见 [tests.rs](src/trader/tests.rs)。

```mermaid
flowchart LR
    T["CTP TraderApi"] --> B["交易线程与账本"]
    Q["天勤 Quote"] -->|"MarketBridge"| B
    A["账户内置 MdApi"] -->|"带时间的估值候选"| B
    A -->|"ctp2_depth"| C["TqSdk 账户链"]
    B -->|"trade 与 notify"| C
    C --> W["TqWebHelper 与 DataExtension"]
    W --> M["MdBridge（挂载独立源时）"]
    S["独立 MdApi 工作线程"] -->|"逐帧"| G["组聚合线程"]
    S -->|"显式观察的单源"| D["最新展示快照"]
    G -->|"实时采用的行情"| D
    G --> R["已结算切片与滚动统计"]
    D -->|"ctp2_md"| M
    M --> API["TqApi.wait_update"]
    API -->|"Position 与 Depth"| P["策略"]
```

图中箭头表示数据返回方向。没有独立行情时，DataExtension 直接与 TqApi 通信。交易请求沿账户链下发。独立源不占用交易账户位置，不创建 `trade` 节点，也不会影响普通 TqSim 的定价。

| 状态 | 唯一写入方 | 策略读取位置 |
| --- | --- | --- |
| 交易手数、委托、成交、资金 | 每个 TqCtp2 的交易线程 | `trade[account_key]`，经 TqSdk 的 `get_*` 接口读取 |
| 天勤行情 | 原有天勤数据链 | `quotes[symbol]` |
| 账户内置盘口 | 该账户的行情线程 | `ctp2_depth[account_key][symbol]` |
| 独立源、组盘口 | 对应源或组的工作线程 | `ctp2_md.sources[source_id][symbol]`、`ctp2_md.groups[group_id][symbol]` |
| 合并前记录、已结算排名 | 源的有界记录区、组的统计模块 | `read_frames`、`read_slices`、`get_latency_stats` |

## 账户与回报

### 启动和关闭

[账户适配器](python/tqsdk_ctp2/account.py) 继承 `TqAccount`，保留原生交易接口和账户选择语义。会话使用调用方提供的前置和 BrokerID，省去 OTG 地址发现，不自动向快期绑定资金账号。本包不额外要求 `tq_direct`。TqApi 仍负责天勤认证、权限与合约资料，CTP 柜台独立完成交易认证。

构造 `TqCtp2` 只保存配置。挂载到 `TqApi` 后启动原生会话，依次连接、认证、登录、确认结算单，再查询全账户持仓、资金、人民币交易参数、委托和当日成交。

私有流采用 QUICK 模式，因此保留启动时的委托与成交全查。首查遇到交错回报时重取批次，核对成交身份和开平累计，避免重复计入已经反映在初始持仓中的成交。

[初始化状态机](src/trader/mod.rs) 只在本批查询完整、已观察的成交得到覆盖且持仓累计量核对通过后发布第一份快照。快照携带 `trade_more_data=False`，多账户启动仍由 TqSdk 等待每个交易账户就绪。单个 TqCtp2 的行情连接不能替代交易会话。交易失败不会触发模拟交易兜底。

- 前置逐项验证、去空白、保序去重，在 `Init()` 前依次 `RegisterFront`。`acct.front_url` 保留注册顺序。账户键使用账户类型、BrokerID、账号和交易前置计算，多个交易前置排序后参与计算。行情地址不改变交易账户键。
- [动态库定位](python/tqsdk_ctp2/libraries.py) 按显式路径、对应环境变量、随包库的顺序执行。未启用的行情侧不加载动态库。`default_library()` 和 `default_library("md")` 分别返回随包交易库和行情库路径。
- [FlowDir](src/common.rs) 在厂商 API 释放前持有流文件目录。默认每次连接采用临时目录。显式 `flow_path` 在构造时解析为绝对根路径，交易与行情分别在 `td/`、`md/` 下保留文件，行情重连复用目录。不同账户、独立源和进程应使用各自的根目录。
- 关闭时先发停止信号以唤醒阻塞读取，再取消异步任务并在 GIL 外等待线程退出。主动查询的等待者得到关闭错误。退出只释放连接，柜台中的活动委托继续由柜台管理。

### 订单与成交

[订单编码](src/trader/orders.rs) 负责将 TqSdk 请求转为 CTP 字段。[账本](src/trader/book.rs) 关联策略订单号、会话、报单引用与柜台系统号。订单回报和逐笔成交可能交错，同一笔成交只计一次。计算剩余手数时，订单累计成交量与去重后的逐笔累计取较大值，避免双计。挂牌组合父单按委托回报维护余量，各腿的实际成交分别更新持仓。

| 指令 | 写法与限制 |
| --- | --- |
| 单腿报单 | 支持期货、期权。方向为 `BUY` 或 `SELL`，开平为 `OPEN`、`CLOSE` 或 `CLOSETODAY`。当前新单使用投机标志 |
| 限价 | `limit_price` 传入有效价格。普通限价单当日有效，挂牌组合价差允许零或负数 |
| 剩余即撤、全成或全撤 | `advanced="FAK"` 或 `advanced="FOK"`。郑商所期货不支持 FOK |
| 市价 | `limit_price=None` 走 AnyPrice 和 IOC。适配器仅在郑商所、大商所和广期所相应合约启用，大商所期权除外 |
| 中金所一档、五档 | `limit_price="BEST"` 或 `"FIVELEVEL"`，使用 IOC，不支持 FOK |
| 上期所、能源中心挂牌组合 | `offset_leg2` 指定第二腿开平。组合父单余量由柜台委托回报决定，实际腿成交分别更新仓位 |
| 郑商所、大商所期货组合移仓 | `is_swap_order=True`，第一腿按传入方向和开平处理 |

[通知适配](python/tqsdk_ctp2/notify.py) 将本会话主动请求的结果映射到 `TqNotify`。328 表示下单确认，329 表示撤单成功，330 表示根据订单状态推断的下单失败，331 的数量为本次实际成交量。柜台明确拒绝时保留 ErrorID。启动全查中的历史成交只进入数据树，不重复发成交通知。策略订单号不跨进程持久化。

报单、撤单和保证金查询的枚举字段取自 `ctp2rs::v1alpha1` 的 `THOST_FTDC_*` 常量。订单回报同时读取 `OrderStatus` 与 `OrderSubmitStatus`。IOC 可能直接收到撤余终态，明确拒单优先。已有成交、明确受理或具有交易所订单号的正常 IOC 终态可以补发一次 328。主动撤单与成交通知单独去重。

## 持仓与权益

### 一笔成交如何反映到账户上

假设原有多仓 3 手，新委托买开 10 手，已成交 3 手。在柜台持仓查询返回之前，策略可以同时看到实时多仓 6 手、剩余委托 7 手，以及仍按原有 3 手计算的持仓盈亏。此时 `acct.native_status["pending_trade_costs"]` 为 `True`，表示新成交仍待持仓查询核对。

| 事件 | 策略能观察到的更新 |
| --- | --- |
| 成交回报 | 立即更新实时今昨仓、委托余量和成交记录。重复成交只记一次 |
| 持仓查询返回前变价 | 用最近一次持仓查询的手数和成本重估。新开的合约可能已有手数，成本与盈亏仍为零 |
| 持仓查询末包 | 更新查询手数、成本、均价、保证金和盈亏。普通合约的实时手数仍由成交驱动 |
| 资金查询末包 | 更新柜台资金基准、已实现盈亏、手续费和保证金，再根据已有的持仓结果重估权益 |
| 全部平仓并复查 | 已平仓方向的成本、均价、持仓盈亏、浮盈和占用保证金归零。保留 Position 活引用，可继续观察重新开仓 |

持仓和资金独立生效。两次查询之间又有成交时，资金结果仍会采用。如果资金先完成，随后返回的持仓结果会用该资金基准重算权益。一次 `wait_update()` 返回不保证所有字段来自同一时点。

### 行情与估值

账户为全账户持仓和活动委托自动补订 Quote。只调用 `get_kline_serial()` 或 `get_tick_serial()` 时，适配器也会从 `set_chart` 提取新增合约，复用 TqApi 的行情订阅。用于估值的是合约最新价，K 线收盘价不参与计算。仅有图表订阅不会创建持仓。

原始行情直接返回。Rust 每 500 毫秒检查一次变价，重算涉及的持仓并汇总人民币账户。因此 Quote 与对应估值可能出现在不同的 `wait_update()` 中。行情中断或必要参数缺失时，先看 `valuation_ready` 和 `missing_quotes`。

| 字段 | 当前计算口径 |
| --- | --- |
| `pos_long_today/his`、`pos_short_today/his` | 投机多空实时今昨仓。对应的 `volume_*` 今昨手数使用同一份实时记录 |
| `pos_long`、`pos_short`、`pos` | TqSdk 根据上述今昨手数派生。净仓为零仍可能有多空两侧持仓 |
| `volume_long_other`、`volume_short` | 全部多头为 `volume_long + volume_long_other`，`volume_short` 已含非投机空头。其他投保类型的明细见 `*_other` |
| `open_cost_*`、`position_cost_*` | 上期所和能源中心分今昨仓返回时，公开成本取今仓行。合并返回时取整行金额。均价和盈亏计算使用今昨两部分 |
| `float_profit`、`position_profit` | 普通期货的浮盈相对开仓价，持仓盈亏相对盯市成本。多空分别计算。账户持仓盈亏排除期权和组合父合约 |
| `close_profit`、`close_profit_by_open` | Position 的 `close_profit` 按柜台返回的持仓行汇总。当前 `close_profit_by_open` 固定为零，不能据此判断实际平仓收益 |
| `market_value` | Position 可以包含期货名义金额。Account 只汇总期权净市值，权利仓为正、义务仓为负 |
| `balance`、`ctp_balance` | 前者为客户权益，后者另含期权净市值。期货持仓盈亏差的绝对值超过 0.01 时按差额更新权益，浮盈不重复加入 |
| `available`、`ctp_available` | 两者使用同一动态值。柜台盈亏算法 `1`、`2`、`3` 分别计入全部、负部、正部持仓盈亏的变化量。未取得参数时按 `1`，其他值不调整 |
| `risk_ratio` | 当 `balance` 为正时，以账户保证金除以 `balance` 更新 |

新开仓占用、组合保证金优惠、手续费和平仓盈亏以柜台查询为准。行情重估只更新人民币账户，未实现跨币种折算。

### 账户估值怎样选价

[MarketBridge](python/tqsdk_ctp2/market.py) 转发天勤合约资料和最新价。只启用交易时沿用 Quote 估值。启用账户内置行情后，[行情线程](src/market/mod.rs) 直接把带时间的价格和重置信号交给交易线程，[估值模块](src/trader/valuation.rs) 按合约维护最近采纳的时间和来源。

1. 交易日以交易登录结果为准。两路价格使用统一的微秒时间戳，校验交易日、时间和价格有效性。天勤合约类别、乘数等资料可以独立到达，不能因报价较旧而丢掉。
2. 只采纳严格更新的行情时间。相同时间保留先采纳的价格。新时间同价时推进时间记录，避免重复估值。行情撤销或断线后保留时间记录，另一来源不能用更旧的缓存覆盖。
3. 在 Python 暂停调用 `wait_update()` 时，已确认订阅且资料齐全的内置行情仍可推动 Rust 重估。待取的估值差量在同一账本代次内合并，完整交易快照分隔代次。恢复事件循环后，Depth、Position 和 Account 可能分轮变化。
4. 期权昨仓的昨结算价可由静态资料或时间落后的有效 Quote 补齐。带时间的资料沿用估值时间校验，补齐时不改变已采纳的最新价。昨仓市值完成定基后，后续报价不会重设该基准。

注意两套时间处理的作用范围。内置行情按交易账户的日期与价格规则估值，独立行情按下文的会话规则还原日期、选择盘口。独立组的结果不会回流到实盘账户。

## 行情接入

### 账户链与独立行情桥

TqSdk 在初始化时检查交易账户类型和初始截面。为了让独立行情能在已有的 TqApi 上启动，[MdBridge](python/tqsdk_ctp2/md_bridge.py) 在初始化完成后保存 API 原有的发送和接收通道，插入一对新的 `TqChan`。每个 API 共用一个桥和一个 `NativeMdHub`。这依赖 TqSdk 3.10.6 的私有接口，升级 SDK 时需重新验证通道、任务取消和差量合并行为。

桥分别记录 `down`（API 正在等回复）和 `up`（原通道还欠一次回复）。上一轮 `wait_update` 如果超时，挂载时要继承 `api._pending_peek`。这能处理以下时序。

| 事件 | down | up | 动作 |
| --- | ---: | ---: | --- |
| 超时之后挂载，原请求仍在途 | 1 | 1 | 沿用该请求 |
| 独立行情先到 | 0 | 1 | 先向 API 交付行情，原回复仍有效 |
| 原账户回报随后到达 | 0 | 0 | 暂存回包 |
| API 再次请求数据 | 0 | 0 | 交付暂存回报，可并入新的独立行情 |

非 peek 的原请求按顺序透传。Rust 只在展示集合从空变成非空时发出唤醒。存在下游请求时，桥通过 `drain` 取出最新快照，过滤旧订阅版本并将无效浮点还原为 NaN。动态字段经 `rtn_data` 和 TqSdk 的增量合并机制更新，因此 `is_changing` 与 `register_update_notify` 都能工作。移除最后一个源后保留透传桥直到 API 关闭，避免切回旧通道时丢失在途数据。

### 订阅归属与故障恢复

- [合约检查](python/tqsdk_ctp2/depth.py) 复用天勤合约资料和权限检查。独立订阅不用等天勤首笔动态报价。用交易所限定的合约代码建立映射，拒绝同一会话中指向不同合约的相同裸 InstrumentID。
- 每源独立连接，同时只发一批订阅或退订，单批最多 100 项。先于确认到达的帧保留原回调时间，确认成功后才放行。分别检查连接代次 `epoch`、底层订阅版本和公开 `revision`，防止重连或重新订阅时接纳旧数据。
- 独立订阅整批通过原生校验后才在数据树登记新引用。等待首帧期间失败时只回滚本批新增的订阅，已登记的引用保留错误或退订状态，重试沿用同一对象。
- 同一次 MdApi 调用可能分段返回多个 `bIsLast=true`，`nRequestID` 也可能始终为 0。按方向和 `InstrumentID` 从本批待确认集合逐项移除，忽略重复、空白和批外的成功回调。订阅拒绝只标记对应合约失败，退订失败按连接异常恢复。集合清空即处理下一批。仍有缺项时继续等到原截止时间，最长 5 秒，超时重连。
- 每源的 `native_status` 在行情工作线程存续期间累计计数。`sub_acks` 和 `unsub_acks` 分别记录逐合约成功确认数，同批重复确认只计一次。`partial_last` 记录收到同方向的末条标志后本批仍有待确认合约的次数。重连会增加 `epoch`，计数持续累计。
- 每个源和合约分别登记单源观察与组需求。首次产生需求时订阅，最后一个需求消失时退订。后加的观察者等待登记后收到的新帧。若组和单源同时观察，任一视图退出不会中断另一视图。
- 断线时使旧连接失效，按 1、2、4 秒退避后重建，恢复当前需求。明确拒登或重试耗尽进入错误状态。健康成员仍可提供组盘口，此时 `degraded` 为真。队列溢出中断受影响的排名，单独计数。
- 重连后，成员须提供正常推进的快照，或与组当前进度及比较盘口完全相同的快照，才能恢复就绪。相同快照仅更新状态，保留首发来源、时钟和 `seq`。组错误信息按源汇总，恢复一路只清除该路错误，其他路的报价不会抹去未恢复的错误。
- 组内每路使用独立有界队列，按源轮换消费。公开盘口按视图、合约保存最新值。可选的 `capture_capacity` 在展示合并前保留已确认订阅的有效帧，满后覆盖旧记录。`lost` 只表示该游标未读取的记录被覆盖，不能据此推断网络丢包。

### 原始日期与交易归属

[时间解析](src/market/time.rs) 保留 `TradingDay`、`ActionDay`、`UpdateTime` 和 `UpdateMillisec`。以合约时段、夜盘开市日映射和前置日期规则还原 `session_day`、`event_date`、`datetime`。会话不唯一时单源保留原始帧，组不采用该候选。

| 规则 | 默认适用范围 | 日期解释 |
| --- | --- | --- |
| `split` | SHFE、INE、CFFEX | 交易日和自然日分列 |
| `trading` | DCE、GFEX | 两列均按交易日解释，反查夜盘起始日。GFEX 暂按该规则处理，保留待核验标志 |
| `natural` | CZCE | 两列均按自然日解释，反查归属交易日 |

独立源可用 `date_rules` 覆盖单个交易所的口径。[夜盘日历](python/tqsdk_ctp2/md.py) 在首次需要时通过后台线程读取节假日 JSON，使用 Python 标准库计算映射。默认使用天勤节假日文件，`TQ_CHINESE_HOLIDAY_URL` 可指定远端地址或本地文件 URI。进程按地址和上海日期缓存最近一次成功结果，同一 `TqApi` 下的自动日历源共用一份映射。读取或解析失败时会报错，下次订阅可重试。

生成范围从上海当日往前 14 天开始，限制在文件首年年初到末年年末。夜盘起始日与次日必须都是开市日，周五只检查下周一。两端任一日休市就跳过，避免跨节假日误配。`night_sessions={"20261211": "20261214"}` 表示 12 月 11 日晚的会话归入 12 月 14 日，传入后替代自动映射。跨午夜只改变自然日，需先确认该品种在相应时段开市。为保持帧字段兼容，`calendar_version` 沿用 `tqsdk` 标记自动日历，`explicit` 标记显式映射。

独立行情只在原始 `TradingDay` 为空且合法 `ActionDay` 等于本连接的登录交易日时尝试推断。日盘允许 DCE 和 CFFEX。夜盘仅允许采用 `trading` 规则的 DCE，要求合约时段和夜盘日历唯一确定自然日。GFEX 的临时日期规则不包含这项推断。成功时置 `session_day_inferred=True`，保留原始空值。非空坏值、登录日不符或无法确定归属时，组不采用该帧。

例如某 DCE 合约的登录日和 `ActionDay` 都是 `20261218`，夜盘映射为 `20261217 → 20261218`。收到 `23:00:00.030` 的收盘快照时，即使 `TradingDay` 为空，也能还原出 `session_day=20261218` 和 `datetime=2026-12-17 23:00:00.030000`。收包时本机是否已过午夜不影响结果。

## 多源行情聚合

### 实盘策略如何消费聚合盘口

交易账户和行情组各自提供一份活引用。策略通过 `api.get_position(symbol, account=acct)` 取得指定账户的 `Position`，通过 `group.sub_market_data(symbol)` 取得该合约的 `Depth`。行情源切换时，`Depth` 对象保持不变，`source`、价格和数量随整份快照更新。行情组不会改变订单的目标账户，也不会接管账户自身的盈亏估值。

[持仓与盘口监控示例](examples/live_md_group.py) 同时观察多空持仓和买卖一档。盘口或持仓变化都可能触发一次检查。两类数据独立更新，策略先核对行情状态和交易归属日，再比较多仓与买一量、空仓与卖一量。`degraded` 表明有成员尚未就绪或已掉线，其他成员仍可提供新盘口。多路前置可能转发同一份市场快照，不能把各路挂单量相加。

### 实时分发

每个组为每个合约保存最近采纳的进度。所有行情源原样保留毫秒值。`E` 为还原后的行情时间，`V` 为累计成交量，`M` 为可比的累计成交额。默认 CZCE 使用 `amount_mode="diagnostic"`，其他交易所默认 `"verified"`。若任一源禁用金额比较，组内该合约只比较 E、V。

```text
同一合约、同一交易日
    可比的每个分量都不回退，且至少一项增加  → 新切片，立即发布
    所有分量相同                           → 核对盘口内容
    任一分量回退                           → 不更新组盘口
```

例如已经接受 101 手时，另一源送来时间更晚的 100 手，仍要拒绝。若这一路随后报 101 手且时间更晚、金额持平，可以发布无新增成交的盘口更新。迟到帧若命中仍开放的旧切片，可补充测速。确认交易日切换后才重置进度，重连不会降低同日累计量。

[组线程](src/market/group.rs) 对新进度选择先接纳的整份快照。相同进度下，比较最新价、持仓量和所选档位的买卖价量。相同内容去重，只允许该切片首发源、同一连接上的连续盘口变化再次发布。其他源的不同内容记为冲突。该规则不保证恢复所有来源的逐笔变化。

### 可选的延迟分析

[统计模块](src/market/stats.rs) 使用本机 SPI 回调入口的共享单调时钟。实时首发由聚合器接纳顺序确定，工作线程排队会改变接纳顺序，故 `adopted_source` 和事后 `leaders` 可能不同。迟到的统计结果不会修改已发布盘口。

- 默认从首次接纳起开放 100 ms，记录每个源在窗口内最早的回调时间。`lag_us` 为各源回调时间减去最早回调时间，再换算为微秒。小于等于 `tie_us` 的来源并列领先。这里衡量同机的相对到达速度，不推算交易所端的发送时间。
- 仅 CZCE 且毫秒字段为 0 的切片额外观察 1 秒，检查同源重复或内容冲突，不延长其他源的入围时限。累计量没有严格推进、没有基线或存在重复时，不能可靠确定对应关系。非零毫秒如实保留，其他交易所的 `.000` 正常处理。
- `matched` 要求预热完成、全员收到且内容可比。`missing`、`conflict`、`ambiguous`、`ineligible`、`interrupted` 分别表示缺样、冲突、歧义、未就绪和中断。胜率以 matched 为分母，覆盖率以全部已结算切片为分母。没有样本时比例为空。
- 订阅确认前缓存的每一帧均保留早到标记，可用于展示和预热。在匹配窗口内，早到帧无论首发还是补片，都会使该切片失去排名资格。
- 明细按结算顺序分页。滚动窗口按秒汇总，最长 300 秒，分位数用直方图估算。统计和展示各自有界，用户暂停调用 `wait_update()` 时，原生聚合和计时仍会继续。

切片匹配与异常处理见[行情组实现](src/market/group.rs)，多源切换、成交量回退和断线重连的验证样例见[独立行情集成测试](tests/test_independent_md.py)。

## 刷新与流控

### 哪些事件会触发查询

| 触发条件 | 查询持仓 | 查询资金 | 查询委托和当日成交 |
| --- | :---: | :---: | :---: |
| QUICK 初始化 | 是 | 是 | 是 |
| 普通委托回报 | 否 | 是 | 否 |
| 新的成交回报 | 是 | 是 | 否 |
| `acct.request_refresh()` | 是 | 是 | 否 |
| 行情变动或挂单静候 | 否 | 否 | 否 |

运行期由私有流维护委托和成交记录。成交后的持仓查询只指定 BrokerID 和 InvestorID，取全账户持仓。多笔成交即使属于不同合约，也能共用一次查询。收到末包只表示本次响应结束，柜台返回的结果仍可能落后于刚发生的成交。

**每类自动刷新最多保留一个待执行任务。** 持仓和资金各有 50 毫秒合并窗口，窗口内的新需求将到期时间延后至最后一次触发后 50 毫秒。任务排队或被流控退回后，同类需求继续合入待执行任务，保留排队位置和请求号。在途查询不改动，期间新增的成交合入下一次刷新。连续密集回报可能延后窗口到期。

### 查询受理、重试和超时

全账户刷新与主动查询在同一个 TraderApi 会话内串行发送。结算单、持仓明细优先于持仓和资金，费率查询排在其后。同优先级按入队顺序处理。已受理的查询不会被抢占。查询等待期间仍可处理行情、报单、撤单和交易回报。

| CTP 本地返回码 | 本包的处理 |
| --- | --- |
| `0` | 请求已受理，按请求号和回报类型等待末包。自动刷新从此时开始计算 5 秒响应超时，匹配的非末包会续期 |
| `-2` | 在途请求已满。连续拒绝时依次等待 50、100、200、400、800 毫秒，之后保持 800 毫秒 |
| `-3` | 查询频率超限。先按 150、300 毫秒尝试恢复，随后按 1 秒窗口等待。距上次受理不足 1 秒时可缩短到窗口剩余时间，最短 100 毫秒。恢复后参考相邻成功受理的间隔，最多 1 秒 |
| 其他非零值 | 当前查询失败，按查询类型报告原因，不返回半份明细 |

没有流控反馈时相邻尝试的最小间隔为 10 毫秒。两次成功受理相隔至少 2 秒时恢复默认间隔。实际配额由交易库与柜台决定。流控拒绝重试使用原请求号。排队及等待配额不消耗自动刷新的响应超时。主动查询另有等待预算，原生队列取 `timeout` 与 25 秒的较小值。

### 主动查询与回包

[api_queries.py](python/tqsdk_ctp2/api_queries.py) 按实例绑定五个柜台查询方法，保留 API 上已有的同名方法。多账户按 `account` 选择会话。Python 通过 token 区分等待者，Rust 通过请求号、回报类型和末包标志组装结果。五个同步查询的 Python 等待上限为 30 秒，等待期间使用 `wait_update` 驱动事件循环。

保证金率优先取合约级记录，缺少时取品种级记录。同级数据冲突时抛出异常。两种手续费查询适用于期货和挂牌期货组合，`scope` 区分 `contract` 和 `product`。不同范围、投保类型和投资单元的记录需分别判断，不能直接相加。无匹配费率会报错，明确返回的零费率保留为零。

报撤单手续费请求没有交易所过滤字段。回报缺少交易所时，包会通过 TqSdk 合约目录核实归属，并填写 `resolved_exchange_id` 和 `exchange_id_source`。无法唯一确认时抛出异常。

`get_settlement_info` 走 TqSdk 自带接口。成功的历史结算单按日期缓存在当前账户会话中。失败结果只对本次调用生效，再次查询会重新请求柜台。历史查询不重复发送结算确认。

### 刷新完成条件

需要主动复查时，可以在同步策略中记录两个独立计数，再登记刷新。下面的停止条件表示观察到两类新结果。并发交易期间，结果也可能来自已经排队的任务。

```python
import time

status = acct.native_status
before_pos = status["position_generation"]
before_funds = status["funding_generation"]
acct.request_refresh()
deadline = time.time() + 15
while (status["position_generation"] <= before_pos
       or status["funding_generation"] <= before_funds):
    if time.time() >= deadline:
        raise TimeoutError(status.get("last_refresh_error") or "仍在等待持仓或资金")
    api.wait_update(deadline=deadline)
print("仍待核对", status["pending_trade_costs"])
```

### 状态字段与排查

在调用 `wait_update()` 的策略里查看 `acct.native_status`。这个字典属于当前会话，适合排查账户启动、估值和查询进度。

| 现象 | 关注字段 | 如何判断 |
| --- | --- | --- |
| 一直没有初始数据 | `phase`、`ready`、`last_error` | 核对前置、认证信息和结算确认。就绪后可读 `trading_day` |
| 有仓位但估值尚未就绪 | `valuation_ready`、`missing_quotes` | 查看缺少报价、乘数或有效估值数据的合约，核对行情授权和合约代码 |
| 手数变化而金额还没变 | `pending_trade_costs`、`position_generation`、`funding_generation` | 后两项是持仓、资金各自生效的结果计数，从 1 开始。观察哪一项还未推进 |
| 复查进度难以判断 | `generation`、`query_generation` | 前者是账户快照发布序号，后者是持仓和资金都已覆盖的联合刷新代次。仅资金刷新不会推进联合代次 |
| 查询慢或频繁限流 | `query_stats` | `cooling` 为合并窗口数，`queued` 含主动查询，`inflight` 为在途类型。`merged` 累计合并次数，`busy`、`rate_limited` 分别累计运行期的 -2 和 -3 |
| 复查失败 | `refresh_errors`、`last_refresh_error` | 记录累计失败次数、最近失败的查询类型与原因。失败分片不会替换上次成功结果 |
| 新单被对账保护阻止 | `position_discrepancies`、`blocked_symbols` | 连续两次没有交错成交的复查仍有手数差异，会阻止相应合约及涉及该腿的组合发新单。仍可撤单，后续无交错成交的复查一致后恢复 |
| 可用资金与预期不同 | `profit_algorithm` | 查看柜台返回的盈亏算法，未取得时为 `None` |

若需跟踪实际调用，可在创建账户前设置 `TQCTP2_TRACE_QUERIES=1`，或运行 `python examples/simnow_7x24_queries.py --trace`。`CTP_QUERY.gap_us` 衡量相邻 CTP 本地调用起点的间隔，`rc` 是本地返回码。`SIMNOW_QUERY.elapsed_s` 才是一次 Python 查询从调用到返回的耗时。

## 构建与验证

源码构建需要 Rust、与目标 Python 同架构的本机构建环境和 maturin 1.16 或更高的 1.x 版本。以下命令在仓库根目录运行，构建与离线测试均无需真实柜台凭据。

```sh
python -m pip install "maturin>=1.16,<2" "tqsdk==3.10.6" pytest
python scripts/build_wheel.py -i python
python scripts/verify_wheels.py
python -m pip install --force-reinstall --no-index --no-deps --find-links dist tqsdk-ctp2
python scripts/check_wheel.py
cargo test --locked --lib
python -m pytest -q tests
```

- `scripts/verify_wheels.py` 按平台比对随包文件和 [SHA256SUMS](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/vendor/ctp/6.7.13/SHA256SUMS)。`scripts/check_wheel.py` 从已安装的包加载交易库和行情库，核对厂商版本。可用 `default_library()` 和 `default_library("md")` 查询随包路径。
- Linux 和 macOS 的端到端测试需要 C++17 编译器，使用与 ctp2rs 匹配的头文件生成离线柜台。Windows 跳过该夹具。覆盖多前置注册、委托和成交通知、持仓与资金交错、清仓重开、行情订阅和查询流控。
- [构建工作流](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/.github/workflows/build.yml) 验证三个平台的 15 个 wheel 和一个源码包。SimNow 启动检查使用单独的凭据环境。[发布工作流](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/.github/workflows/publish.yml) 在发布 GitHub Release 时复用同一提交的已验证产物，普通推送不会触发 PyPI 发布。

### 持续部分成交回放

默认测试跳过约 47 秒的长回放。单独运行以下命令，可以检查限流期间的请求合并、待执行任务数和最后一笔成交后的收敛时间。

```sh
cargo test --locked --lib full_length_partial_fill_replay -- --ignored --nocapture
```

该测试模拟一笔 1,000 手委托，每 200 毫秒产生 4 笔一手成交，累计成交 924 手。模拟柜台全程每秒最多受理一次查询。测试核对剩余 76 手、持仓成本、账户保证金和队列清空情况。实际柜台延迟还取决于行情、配额和响应速度。

### 独立行情回归入口

- [独立行情集成测试](tests/test_independent_md.py) 使用 [C++ MdApi 夹具](tests/fixture_md.cpp)，覆盖同一动态库的多路 SPI、首帧确认、订阅复用、时间还原、游标覆盖及成交量回退。
- [账户内置行情测试](tests/test_td_market_time.py) 覆盖实盘估值择价、交易查询和独立源共存。外部传输由本地夹具替换。
- [只读采集脚本](examples/independent_md.py) 用于实际环境核验。用同一合约的原始帧对照组内切片，记录前置、时段、日期字段、回调时间和窗口参数。若两个来源的盘口深度或更新频率不同，应先评估共同样本覆盖率。
- 各平台构建、源码包校验和发包演练详见 [PACKAGING.md](scripts/PACKAGING.md)。
