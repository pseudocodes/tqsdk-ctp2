# tqsdk-ctp2

把 CTP 账户接入原版 TqSdk。策略只需在创建 `TqApi` 时传入 `TqCtp2`，之后照常使用 `get_position()`、`get_account()`、`insert_order()`、`cancel_order()` 和 `wait_update()`。

**从 `tqsdk_ctp2` 导入 `TqCtp2`，从 `tqsdk` 导入 `TqApi` 和 `TqAuth`。** 每个账户由独立的 Rust 工作线程调用 CTP TraderApi 处理登录、交易回报和柜台查询。默认使用天勤 Quote 估值，可选接入 [CTP 深度行情](#ctp-深度行情)。无需改动 tqsdk-python 源码。

[安装](#安装) · [快速开始](#快速开始) · [升级到 0.2.2](#升级到-022) · [账户参数](#账户参数) · [CTP 深度行情](#ctp-深度行情) · [持仓与权益](#持仓与权益) · [交易与通知](#交易与通知) · [柜台查询](#柜台查询) · [刷新与流控](#刷新与流控) · [排查问题](#排查问题) · [构建与验证](#构建与验证)

## 安装

当前仓库版本为 **0.2.2**，依赖 `tqsdk==3.10.6`，使用 `ctp2rs 0.1.12-alpha.1` 和 CTP 6.7.13。建议在独立的 Python 虚拟环境中安装。

从 PyPI 安装已发布版本，并检查实际安装的版本号。

```sh
python -m pip install --upgrade tqsdk-ctp2
python -c "from importlib.metadata import version; print(version('tqsdk-ctp2'), version('tqsdk'))"
```

如果包索引尚未提供 0.2.2，可以在本仓库根目录执行 `python -m pip install .`。从源码安装需要 Rust 工具链，详见[构建与验证](#构建与验证)。

| 平台 | 标准 CPython 3.10–3.14 | 随包 CTP 运行库 |
| --- | --- | --- |
| Linux x86_64，glibc 2.17+ | CI 构建各版本 wheel | `.so` |
| Windows x86_64 | CI 构建各版本 wheel | `.dll` |
| macOS Apple Silicon，11+ | CI 构建各版本 wheel | 通用 framework |
| macOS Intel，10.15+ | 支持本地构建 | 通用 framework |

项目按 CPython 小版本和平台分别打包，未覆盖自由线程版 CPython 与 PyPy。已安装匹配的 wheel 时，无需另外下载 CTP 库或安装 Rust。

## 快速开始

下面的 SimNow 示例会登录、确认结算单并观察持仓和资金变化，不会报单或撤单。先在运行环境中设置两组凭据。请勿将密码写入脚本、提交记录或命令行参数。

| 环境变量 | 用途 |
| --- | --- |
| `SIMNOW_USER_0`、`SIMNOW_PASS_0` | SimNow 交易账号和密码 |
| `TQ_AUTH_USER`、`TQ_AUTH_PASS` | 快期账号和密码，供 `TqAuth` 使用 |

```python
import os

from tqsdk import TqApi, TqAuth, TqNotify
from tqsdk_ctp2 import TqCtp2

acct = TqCtp2(
    account_id=os.environ["SIMNOW_USER_0"],
    password=os.environ["SIMNOW_PASS_0"],
    front_broker="9999",
    front_url="tcp://182.254.243.31:30002",
    app_id="simnow_client_test",
    auth_code="0000000000000000",
)
auth = TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"])
symbol = "CFFEX.TL2703"  # 换成需要观察的挂牌合约

with TqApi(account=acct, auth=auth, debug=False, disable_print=True) as api:
    position = api.get_position(symbol)
    funds = api.get_account()
    notices = TqNotify(api)
    print(acct.native_status["trading_day"], symbol, position.pos, funds.balance)

    while True:
        api.wait_update()
        if api.is_changing(position, ["pos_long", "pos_short", "position_profit", "float_profit"]):
            print(symbol, position.pos_long, position.pos_short,
                  position.position_profit, position.float_profit)
        if api.is_changing(funds, ["balance", "available", "margin", "risk_ratio"]):
            print(funds.currency, funds.balance, funds.available, funds.margin, funds.risk_ratio)
        for notice in notices.get_notifies():
            print(notice["code"], notice["level"], notice["content"])
```

`position` 和 `funds` 是活引用，循环外取一次即可。按 Ctrl-C 退出。需要观察全账户时调用 `api.get_position()`，按合约代码访问各个 Position。策略没有手动订阅的持仓合约也会参与估值。

### 仓库中的示例

| 运行命令 | 用途 |
| --- | --- |
| `python examples/simnow.py --symbol CFFEX.TL2703` | [观察持仓、资金与通知](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/examples/simnow.py)，使用标准环境前置 30002 |
| `python examples/simnow_depth.py --symbol SHFE.au2702 SHFE.ag2702` | 第一套 SimNow 环境，交易前置 30001、行情前置 30011。批量订阅、观察更新、退订与重订，不发单、不撤单 |
| `python examples/simnow_7x24_queries.py --trace` | [连续查询四类柜台数据](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/examples/simnow_7x24_queries.py)，使用 7×24 环境前置 40001。可用 `--symbol` 和 `--order-symbol` 更换合约 |
| `python examples/simnow_native.py` | [仅检查原生会话](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/examples/simnow_native.py)，读取初始账户快照后退出。只需要 SimNow 凭据，不启动 TqApi 或行情连接 |

上述地址和合约均为示例。请按使用环境确认前置可用性和合约挂牌情况。标准环境与 7×24 环境应分别配置。

## 升级到 0.2.2

从 0.2.1 升级时，默认仍使用临时目录。如需保留 CTP 流文件，请为每个账户设置独立的 [`flow_path`](#账户参数)。

从 0.2.0 升级时，原有账户配置无需修改，默认继续使用天勤 `Quote` 估值。如需同时使用 [CTP 深度行情](#ctp-深度行情)，请保留交易前置 `front_url`，另设行情前置 `md_front_url`，再通过 `api.sub_market_data()` 订阅合约。

从 0.1.1 升级时，建议先检查以下三处。完整变更见 [CHANGELOG](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/CHANGELOG.md)。

1. **前置地址统一使用 `front_url`。** 如果原来使用关键字别名，请改用 `front_url`。第四个位置参数仍有效，多前置可以直接传英文逗号分隔的字符串。
2. **策略按字段判断变化。** 订单余量和实时手数随回报更新，成本和资金各自等待查询结果。不要再用 `volume_long` 与 `pos_long` 的差值推断持仓查询是否结束。可查看 `native_status` 中的持仓和资金计数。
3. **检查资金记录和风控公式。** `ctp_balance` 包括期权净市值，`ctp_available` 与 `available` 使用同一动态值。需要对账时，请区分动态估值和结算单金额。

## 账户参数

前六个必填参数后用 `**configs` 接收表中的关键字选项。也可用 `TqCtp2(**config)` 展开一份配置字典。未知选项在构造时被拒绝。

```text
TqCtp2(
    account_id, password, front_broker, front_url, app_id, auth_code,
    **configs
)
```

前六项的名称和顺序与 TqSdk 的 `TqCtp` 一致。连接期货公司柜台时，请使用该柜台提供的账号、前置及认证信息。

| 参数 | 含义和约束 |
| --- | --- |
| `account_id`、`password` | CTP 账号和密码，分别最多 12、40 字节 |
| `front_broker` | BrokerID，最多 10 字节 |
| `front_url` | 单个或多个完整的 `tcp://host:port`，支持字符串、列表和元组 |
| `app_id`、`auth_code` | 程序化接入认证信息，分别最多 32、16 字节 |
| `library_path` | 自备的兼容 TraderApi 动态库路径。优先级依次为显式参数、环境变量 `TQCTP2_TRADER_LIBRARY`、随包交易库 |
| `md_front_url` | 可选行情前置。格式与 `front_url` 相同，默认 `None`。只配置行情前置无法启动账户 |
| `md_library_path` | 可选兼容 MdApi 库。优先级为显式路径、环境变量 `TQCTP2_MD_LIBRARY`、随包行情库。仅在启用 MD 时使用 |
| `flow_path` | 可选的 CTP 流文件根目录，接受字符串或 `Path`。默认 `None`，TD 和 MD 各用独立临时目录，释放对应 API 时清理 |
| `production_mode` | 传给厂商 TraderApi 和 MdApi 创建函数的模式参数，默认 `True`。连接哪套柜台取决于前置和账号 |
| `timeout` | 初始化总超时，单位秒，允许 1–55，默认 45。也影响主动查询的等待预算 |
| `user_product_info` | 可选 ASCII 产品标识，认证和登录请求均填写。取第一个空字符前的内容，最多 10 字节 |

账号、密码、BrokerID、AppID 和 AuthCode 都必须为非空 ASCII 字符串且不含空字符。程序在加载交易会话前校验长度。

例如，设置 `flow_path="./flows/account_a"` 后，TD 启动时创建 `flows/account_a/td/`，启用 MD 时再创建 `flows/account_a/md/`。MD 重连复用原目录，关闭会话后两边的文件均保留。相对路径按创建账户时的工作目录解析，实际根目录可从 `acct.config["flow_path"]` 读取。请为同时运行的账户或进程分别指定根目录，避免共用流文件。

### 多个前置

下列写法均可作为 `front_url` 的值。

```python
single = "tcp://182.254.243.31:30002"
multiple = "tcp://182.254.243.31:30001,tcp://182.254.243.31:30002"
fronts = ["tcp://182.254.243.31:30001", "tcp://182.254.243.31:30002"]
```

每项都要包含协议和端口，IPv6 地址使用方括号。程序去掉两端空白，按首次出现顺序去重，在 `Init()` 前为每个地址分别调用 `RegisterFront`。实际连接由 CTP SDK 选择。只读属性 `acct.front_url` 返回用逗号连接的规范化地址。空项、缺失端口和无效端口会在连接前报错。

### 启动和关闭

构造 `TqCtp2` 只保存配置。挂载到 `TqApi` 后启动原生会话，依次连接、认证、登录、确认结算单，再查询全账户持仓、资金、人民币交易参数、委托和当日成交。

私有流采用 QUICK 模式，因此保留启动时的委托与成交全查。首查遇到交错回报时重取批次，核对成交身份和开平累计，避免重复计入已经反映在初始持仓中的成交。

- 通过 `TqApi` 使用时仍需 `TqAuth` 登录并获取行情授权。本包不要求快期 `tq_direct` 权限，也不向快期自动绑定资金账号。柜台认证仍由 CTP 执行。
- 同一 `TqCtp2` 实例只允许一个活动会话，不支持回测。使用 `TqMultiAccount` 时，交易和查询方法需要明确传入 `account=acct`。
- 退出 `with` 会关闭本地会话，不会撤销柜台上的活动委托。交易连接断开后当前会话终止，重新连接时需核对已有委托和当日成交。

## CTP 深度行情

从 0.2.1 起，配置了 `md_front_url` 的账户会在交易会话就绪后启动 MdApi，复用该账户的登录信息。请确保两个前置和动态库属于可信的同一环境。天勤连接、合约服务和 TqAuth 仍需正常初始化。

```python
from tqsdk import TqApi
from tqsdk_ctp2 import Depth, TqCtp2

# td 是含六个必填参数的账户配置，auth 是已创建的 TqAuth。
acct = TqCtp2(**td, md_front_url="tcp://182.254.243.31:30011")
with TqApi(account=acct, auth=auth) as api:
    symbol = "SHFE.au2702"  # 换成有行情的挂牌合约
    depth: Depth = api.sub_market_data(symbol, account=acct, timeout=30)
    try:
        print(depth.datetime, depth.last_price, depth.bid_price1, depth.ask_price1)
        while api.wait_update():
            if depth.state == "live" and api.is_changing(depth, "seq"):
                print(depth.datetime, depth.last_price)
    finally:
        api.unsub_market_data(symbol, account=acct)
```

- 仅在挂载带 MD 的账户时，当前 API 才有这两个同步方法。多账户传入 `account=acct`。单个合约返回 `Depth`，非空列表或元组按原顺序返回活引用列表。重复订阅复用对象，不增加引用计数。
- 订阅等待合约资料、前置确认及本轮第一帧，默认总计 30 秒。无需先调 `get_quote()`。超时抛出 `TqTimeoutError`，柜台拒绝抛出 `Ctp2Error`。批量失败只撤销本次新增的需求。
- 退订后本地停止接受该合约的 MD 价格。继续调用 `wait_update()`，通过原引用的 `state` 观察 `unsubscribed`。连接断开时进入 `disconnected`，重登后只恢复仍有需求的合约。最近一次盘口可能保留，使用前检查 `state == "live"`。用 `acct.native_status["md"]` 查看阶段、连接代次、接收帧数及最近错误。
- `Depth` 和天勤 `Quote` 分别更新。订阅 MD 不改写天勤盘口、Tick 或 K 线。双源估值仅接受本账户的有效价格，按行情时间比较，同一时间保留先采纳的价格。行情回放时间倒退或交易日不符时，Depth 可能变化而持仓估值不变。公开 Depth 提供最新快照，高频时 `seq` 允许跳号。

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

| 字段 | 0.2.2 的计算口径 |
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

## 交易与通知

使用 TqSdk 的 `api.insert_order(..., account=acct)`、`api.cancel_order(order, account=acct)`、`api.get_order()` 和 `api.get_trade()`。发送请求后继续调用 `wait_update()`，根据委托状态、剩余手数和实际成交判断结果。下表列出适配器可编码的指令，具体可用范围还取决于 TqSdk、合约、交易所和柜台。

| 指令 | 写法与限制 |
| --- | --- |
| 单腿报单 | 支持期货、期权。方向为 `BUY` 或 `SELL`，开平为 `OPEN`、`CLOSE` 或 `CLOSETODAY`。当前新单使用投机标志 |
| 限价 | `limit_price` 传入有效价格。普通限价单当日有效，挂牌组合价差允许零或负数 |
| 剩余即撤、全成或全撤 | `advanced="FAK"` 或 `advanced="FOK"`。郑商所期货不支持 FOK |
| 市价 | `limit_price=None` 走 AnyPrice 和 IOC。适配器仅在郑商所、大商所和广期所相应合约启用，大商所期权除外 |
| 中金所一档、五档 | `limit_price="BEST"` 或 `"FIVELEVEL"`，使用 IOC，不支持 FOK |
| 上期所、能源中心挂牌组合 | `offset_leg2` 指定第二腿开平。组合父单余量由柜台委托回报决定，实际腿成交分别更新仓位 |
| 郑商所、大商所期货组合移仓 | `is_swap_order=True`，第一腿按传入方向和开平处理 |

上期所和能源中心的价差代码可以在调用 `get_quote()` 或 `insert_order()` 前转换成 CTP 写法。

```python
from tqsdk_ctp2 import ctp_symbol, md_symbol

spread = ctp_symbol("SHFE.au2610-au2704")
assert spread == "SHFE.SP au2610&au2704"
assert md_symbol(spread) == "SHFE.au2610-au2704"
```

### 如何判断部分成交、撤单和拒单

在快速开始的循环中，可以加入下面的代码观察已有委托。它只读取订单状态。

```python
for order in api.get_order(account=acct).values():
    if api.is_changing(order, ["status", "volume_left", "last_msg"]):
        print(order.order_id, order.status, order.volume_left, order.last_msg)
```

- `order.volume_orign` 是原始手数，沿用 TqSdk 的字段拼写。`volume_left` 为原始手数减已确认成交量。订单累计成交量与去重后的逐笔累计取较大值，避免双计。
- `status == "FINISHED"` 表示委托已结束。撤成或拒单也会结束，需结合 `volume_left`、`last_msg` 和成交记录判断。发送撤单请求不会立即结束原委托，拒撤后原单可能仍有效。
- `TqNotify` 会收到本会话发起的交易通知。常用代码为 328 下单成功、329 撤单成功、330 根据订单状态推断下单失败、331 成交通知。明确的柜台拒绝会保留 ErrorID。331 的手数为本次实际成交手数。
- 登录时查到的历史成交可通过 `get_trade()` 读取，不会重新播发成交通知。策略订单 ID 不跨进程持久化，重新登录后应按柜台记录核对。

[手动 SimNow 交易验收工具](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/integration/simnow_orders.py) 与只读示例分开。该工具需要显式传入 `--execute`，会提交模拟委托。自动化测试不调用它。

## 柜台查询

挂载 `TqCtp2` 后，包会给当前 `TqApi` 实例注册五个同步查询方法。已有同名方法会保留，最后一个原生账户关闭时移除本包注册的方法。在同步策略代码中调用，单账户可省略 `account=acct`。这五个方法不支持在正在运行的异步事件循环中调用。

| 方法 | 返回值和用途 |
| --- | --- |
| `get_margin_rates(symbol)` | 普通期货投机保证金率，返回 `[多仓按金额比例, 空仓按金额比例]`。不含固定每手金额。相对费率会抛出 `Ctp2Error` |
| `get_margin_rate_details(symbol)` | 返回 `long_by_money`、`short_by_money`、`long_by_volume`、`short_by_volume`、`is_relative`、`source_instrument` 等字段 |
| `get_commission_rates(symbol)` | 开仓、平仓、平今手续费记录。字段前缀为 `open_`、`close_`、`close_today_`，后缀 `by_money` 表示金额比例，`by_volume` 表示每手金额 |
| `get_order_commission_rates(symbol)` | 报撤单费用记录，含 `hedge_flag`、`order_by_volume`、`cancel_by_volume`、`order_by_trade` 和 `cancel_by_trade` |
| `get_position_details(symbol=None)` | 逐笔持仓明细列表。传合约只查该合约，省略合约查询全账户，无记录返回 `[]`。明细查询不修改 `get_position()` 的汇总 |

下例可放入快速开始的 `with` 代码块，在 `while True` 之前执行。示例合约需替换为柜台可查询的挂牌合约。

```python
from tqsdk_ctp2 import Ctp2Error

try:
    contract = "SHFE.cu2701"
    rate = api.get_margin_rate_details(contract, account=acct)
    print(rate["source_instrument"], rate["is_relative"], rate["long_by_money"])
    for row in api.get_commission_rates(contract, account=acct):
        print(row["scope"], row["open_by_money"], row["open_by_volume"])
    for row in api.get_order_commission_rates("CFFEX.IF2701", account=acct):
        print(row["hedge_flag"], row["order_by_volume"], row["cancel_by_volume"])
    print("持仓明细条数", len(api.get_position_details(account=acct)))
except Ctp2Error as exc:
    print("柜台查询失败", type(exc).__name__)
```

保证金率优先取合约级记录，缺少时取品种级记录。同级数据冲突时抛出异常。两种手续费查询适用于期货和挂牌期货组合，`scope` 区分 `contract` 和 `product`。不同范围、投保类型和投资单元的记录需分别判断，不能直接相加。无匹配费率会报错，明确返回的零费率保留为零。

报撤单手续费请求没有交易所过滤字段。回报缺少交易所时，包会通过 TqSdk 合约目录核实归属，并填写 `resolved_exchange_id` 和 `exchange_id_source`。无法唯一确认时抛出异常。

### 历史结算单

使用 TqSdk 自带的同步接口，交易日传入八位整数。成功结果会在本次会话内缓存。查询历史结算单不会重复发起结算确认。

```python
from tqsdk.lib import parse_settlement_info

text = api.get_settlement_info(20261210, account=acct)
if text:
    statement = parse_settlement_info(text)
```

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

### 查询受理、重试和超时

全账户刷新与主动查询在同一个 TraderApi 会话内串行发送。结算单、持仓明细优先于持仓和资金，费率查询排在其后。同优先级按入队顺序处理。已受理的查询不会被抢占。查询等待期间仍可处理行情、报单、撤单和交易回报。

| CTP 本地返回码 | 本包的处理 |
| --- | --- |
| `0` | 请求已受理，按请求号和回报类型等待末包。自动刷新从此时开始计算 5 秒响应超时，匹配的非末包会续期 |
| `-2` | 在途请求已满。连续拒绝时依次等待 50、100、200、400、800 毫秒，之后保持 800 毫秒 |
| `-3` | 查询频率超限。先按 150、300 毫秒尝试恢复，随后按 1 秒窗口等待。距上次受理不足 1 秒时可缩短到窗口剩余时间，最短 100 毫秒。恢复后参考相邻成功受理的间隔，最多 1 秒 |
| 其他非零值 | 当前查询失败，按查询类型报告原因，不返回半份明细 |

没有流控反馈时相邻尝试的最小间隔为 10 毫秒。两次成功受理相隔至少 2 秒时恢复默认间隔。实际配额由交易库与柜台决定。流控拒绝重试使用原请求号。排队及等待配额不消耗自动刷新的响应超时。主动查询另有等待预算，原生队列取 `timeout` 与 25 秒的较小值。

## 排查问题

先在调用 `wait_update()` 的策略里查看 `acct.native_status`。这个字典属于当前会话，适合排查账户启动、估值和查询进度。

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

若需跟踪实际调用，可在创建账户前设置 `TQCTP2_TRACE_QUERIES=1`，或运行上面的 `--trace` 示例。`CTP_QUERY.gap_us` 衡量相邻 CTP 本地调用起点的间隔，`rc` 是本地返回码。`SIMNOW_QUERY.elapsed_s` 才是一次 Python 查询从调用到返回的耗时。

## 构建与验证

源码构建需要 Rust、与目标 Python 同架构的本机构建环境和 maturin 1.16 或更高的 1.x 版本。以下命令在仓库根目录运行，构建与离线测试均无需真实柜台凭据。

```sh
python -m pip install "maturin>=1.16,<2" "tqsdk==3.10.6" pytest
python scripts/build_wheel.py -i python
python scripts/verify_wheels.py
python -m pip install --force-reinstall --no-index --no-deps --find-links dist "tqsdk-ctp2==0.2.2"
python scripts/check_wheel.py
cargo test --locked --lib
python -m pytest -q tests
```

- `scripts/verify_wheels.py` 按平台比对随包文件和 [SHA256SUMS](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/vendor/ctp/6.7.13/SHA256SUMS)。`scripts/check_wheel.py` 从已安装的包加载交易库和行情库，核对厂商版本。可用 `default_library()` 和 `default_library("md")` 查询随包路径。
- Linux 和 macOS 的端到端测试需要 C++17 编译器，使用与 ctp2rs 匹配的头文件生成离线柜台。Windows 跳过该夹具。覆盖多前置注册、委托和成交通知、持仓与资金交错、清仓重开、行情订阅和查询流控。
- [构建工作流](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/.github/workflows/build.yml) 验证三个平台的 15 个 wheel 和一个源码包。主分支另有 SimNow 启动检查。[发布工作流](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/.github/workflows/publish.yml) 在发布 GitHub Release 时复用同一提交的已验证产物。推送主分支不会自动发布到 PyPI。

### 持续部分成交回放

默认测试跳过约 47 秒的长回放。单独运行以下命令，可以检查限流期间的请求合并、待执行任务数和最后一笔成交后的收敛时间。

```sh
cargo test --locked --lib full_length_partial_fill_replay -- --ignored --nocapture
```

该测试模拟一笔 1,000 手委托，每 200 毫秒产生 4 笔一手成交，累计成交 924 手。模拟柜台全程每秒最多受理一次查询。测试核对剩余 76 手、持仓成本、账户保证金和队列清空情况。0.2.0 的调度与估值改动已经过离线回放，尚未在实盘验收。实际柜台延迟取决于行情、配额和响应速度。

## 许可证

项目原创源码采用 [Apache License 2.0](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/LICENSE)。随包提供的 CTP SDK 动态库、头文件和 framework 资源保留厂商原有条款，详见 [NOTICE](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/NOTICE)。
