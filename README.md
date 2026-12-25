# tqsdk-ctp2

在原版 TqSdk 中使用 CTP 交易账户、订阅独立深度行情，或把多个行情前置的报价聚合成一份实时盘口。已有策略可以继续使用 `TqApi`、`wait_update()` 和 `is_changing()`。

[安装](#安装) · [账户行情](#随交易账户订阅行情) · [独立行情](#独立订阅一路行情) · [实盘多源行情](#实盘使用多源行情) · [柜台查询](#柜台查询) · [使用约束](#使用约束) · [常见问题](#常见问题)

## 快速开始

用 `TqCtp2` 登录 SimNow，读取资金和持仓。运行前设置快期凭据 `TQ_AUTH_USER`、`TQ_AUTH_PASS` 及 SimNow 凭据 `SIMNOW_USER_0`、`SIMNOW_PASS_0`。示例会自动确认结算单，不报单、不撤单。

```python
import os

from tqsdk import TqApi, TqAuth
from tqsdk_ctp2 import TqCtp2

auth = TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"])
acct = TqCtp2(
    account_id=os.environ["SIMNOW_USER_0"],
    password=os.environ["SIMNOW_PASS_0"],
    front_broker="9999",
    front_url="tcp://182.254.243.31:30002",
    app_id="simnow_client_test",
    auth_code="0000000000000000",
)

with TqApi(account=acct, auth=auth) as api:
    funds = api.get_account()
    positions = api.get_position()
    print(acct.native_status["trading_day"], funds.balance, funds.available)
    for symbol, pos in positions.items():
        print(symbol, pos.pos_long, pos.pos_short)

    while api.wait_update():
        if api.is_changing(funds, ["balance", "available"]):
            print(funds.balance, funds.available)
```

`funds` 和 `positions` 会随 `wait_update()` 更新，循环外取一次即可。按 Ctrl-C 退出。**关闭 API 不会撤销柜台上仍有效的委托。** 切换到自己的期货公司时，请替换全部柜台配置，并把密码保存在代码之外。

## 安装

从 PyPI 安装或升级。使用本地源码时，在仓库根目录执行 `python -m pip install .`。

```sh
python -m pip install --upgrade tqsdk-ctp2
```

使用独立行情和多源聚合前，检查当前 Python 环境是否提供所需接口。

```sh
python -c "from tqsdk_ctp2 import TqCtp2, TqCtpMd, TqMdGroup, Depth"
```

依赖 `tqsdk==3.10.6`，随包提供 CTP 6.7.13。支持标准 CPython 3.10–3.14。Linux x86_64（glibc 2.17+）、Windows x86_64、macOS Apple Silicon（11+）提供平台 wheel。macOS Intel（10.15+）可本地构建。安装匹配的 wheel 无需另装 Rust 或 CTP 库，从源码安装需要 Rust 工具链。

## 选择行情接口

| 我想做什么 | 使用哪个接口 | 对账户的影响 |
| --- | --- | --- |
| 用天勤报价观察持仓 | `api.get_quote(symbol)` | `TqCtp2` 默认用天勤报价估值 |
| 同时用本账户的 CTP 行情估值 | 构造 `TqCtp2` 时传 `md_front_url`，调用 `api.sub_market_data()` | 本账户订阅的有效新价可参与估值 |
| 只接 CTP 行情前置 | `TqCtpMd` | 无需 CTP 交易前置、AppID、AuthCode |
| 在实盘策略中使用多路行情 | `TqMdGroup` | 策略用一份聚合盘口观察行情，持仓和交易仍归指定账户 |

CTP 盘口使用独立的 `Depth` 对象，不改写 `api.get_quote()`、Tick 或 K 线。独立源和组不会改变原交易账户的估值或普通 `TqSim` 的撮合价格。所有通过 `TqApi` 运行的示例都需要有效的 `TqAuth` 和相应行情权限。

### 随交易账户订阅行情

沿用快速开始的 `auth` 和凭据。交易与行情地址应来自同一环境。下面用 SimNow 第一套前置，`TEST_SYMBOL` 填入正在交易的挂牌合约，例如 `SHFE.rb2705`。

```python
acct = TqCtp2(
    os.environ["SIMNOW_USER_0"], os.environ["SIMNOW_PASS_0"], "9999",
    "tcp://182.254.243.31:30001", "simnow_client_test", "0000000000000000",
    md_front_url="tcp://182.254.243.31:30011",
)
symbol = os.environ["TEST_SYMBOL"]
with TqApi(account=acct, auth=auth) as api:
    depth = api.sub_market_data(symbol, account=acct, timeout=30)
    try:
        print(depth.datetime, depth.bid_price1, depth.ask_price1)
        while api.wait_update():
            if depth.state == "live" and api.is_changing(depth, "seq"):
                print(depth.datetime, depth.last_price, depth.volume)
    finally:
        api.unsub_market_data(symbol, account=acct)
```

### 独立订阅一路行情

只想看 CTP 盘口时，用 `TqCtpMd` 连接行情前置。这个单源示例用 `TqSim` 创建 `TqApi`，不登录 CTP 交易柜台，也不报单。

运行前设置快期凭据 `TQ_AUTH_USER`、`TQ_AUTH_PASS` 和一个正在交易的合约 `TEST_SYMBOL`（例如 `SHFE.rb2705`）。单源示例只需配置 A，双源示例还需配置 B。

| 配置项 | 行情源 A | 行情源 B |
| --- | --- | --- |
| 行情前置地址（`tcp://主机:端口`） | `MD_A_FRONT` | `MD_B_FRONT` |
| BrokerID | `MD_A_BROKER` | `MD_B_BROKER` |
| 账号 | `MD_A_USER` | `MD_B_USER` |
| 密码（前置允许时可设为空串） | `MD_A_PASS` | `MD_B_PASS` |

```python
import os

from tqsdk import TqApi, TqAuth, TqSim
from tqsdk_ctp2 import TqCtpMd

auth = TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"])
symbol = os.environ["TEST_SYMBOL"]
md = TqCtpMd(
    account_id=os.environ["MD_A_USER"],
    password=os.environ["MD_A_PASS"],
    front_broker=os.environ["MD_A_BROKER"],
    md_front_url=os.environ["MD_A_FRONT"],
    name="A",
)

with TqApi(account=TqSim(), auth=auth) as api:
    md.attach(api)
    depth = md.sub_market_data(symbol)
    print(depth.datetime, depth.last_price)
    while api.wait_update():
        if depth.state == "live" and api.is_changing(depth, "seq"):
            print(depth.datetime, depth.bid_price1, depth.ask_price1)
```

### 实盘使用多源行情

**一个交易账户，两路行情，一份盘口。** 假设账户持有 6 手多仓，想监控买一档的挂单量是否少于 6 手。策略从 `TqCtp2` 读取持仓，从 `TqMdGroup` 读取同一合约的聚合盘口。每次行情推进，组都会采用先接纳的那一路完整报价。策略始终读取同一个 `depth`，无需自行切换前置。

**这个示例会登录实盘交易柜台并自动确认结算单，只做监控，不报单、不撤单。** 请使用同一市场环境的普通期货合约和两路行情。按[行情配置表](#独立订阅一路行情)准备 A、B、快期凭据和 `TEST_SYMBOL`，另外设置下方 `CTP_` 开头的六项交易凭据。

```python
import os
import time

from tqsdk import TqApi, TqAuth
from tqsdk_ctp2 import TqCtp2, TqCtpMd, TqMdGroup

env = os.environ
symbol = env["TEST_SYMBOL"]
auth = TqAuth(env["TQ_AUTH_USER"], env["TQ_AUTH_PASS"])

# 1. 交易账户提供持仓，不需要在这里配置行情前置。
acct = TqCtp2(
    account_id=env["CTP_ACCOUNT_ID"], password=env["CTP_PASSWORD"],
    front_broker=env["CTP_BROKER_ID"], front_url=env["CTP_TD_FRONT"],
    app_id=env["CTP_APP_ID"], auth_code=env["CTP_AUTH_CODE"],
)

# 2. 两条独立行情连接组成一个组。
md_a = TqCtpMd(
    account_id=env["MD_A_USER"], password=env["MD_A_PASS"],
    front_broker=env["MD_A_BROKER"], md_front_url=env["MD_A_FRONT"], name="A",
)
md_b = TqCtpMd(
    account_id=env["MD_B_USER"], password=env["MD_B_PASS"],
    front_broker=env["MD_B_BROKER"], md_front_url=env["MD_B_FRONT"], name="B",
)
group = TqMdGroup([md_a, md_b], name="best")

with TqApi(account=acct, auth=auth) as api:
    # 3. 只向组订阅一次。position 和 depth 都是持续更新的活引用。
    group.attach(api)
    position = api.get_position(symbol, account=acct)
    depth = group.sub_market_data(symbol)

    # 4. 每次检查都直接用组盘口里的买一量，来源可以是 A 或 B。
    def check_position():
        if depth.state != "live" or depth.session_day != acct.native_status["trading_day"]:
            return
        if not 0 <= time.time_ns() - depth.received_at_ns <= 3_000_000_000:
            return
        print(depth.datetime, "来源", depth.source,
              "多仓", position.pos_long, "买一量", depth.bid_volume1)
        if position.pos_long > depth.bid_volume1:
            print("买一量比多仓少", position.pos_long - depth.bid_volume1, "手")

    check_position()  # 首帧
    while api.wait_update():
        if (api.is_changing(depth, ["seq", "state", "degraded"])
                or api.is_changing(position, "pos_long")):
            check_position()
```

示意输出中，第二次更新由 B 提供。多仓仍为 6 手，买一量降至 3 手，触发提醒。

```text
2026-12-17 10:00:00.000000 来源 A 多仓 6 买一量 8
2026-12-17 10:00:00.500000 来源 B 多仓 6 买一量 3
买一量比多仓少 3 手
```

两路前置可能转发同一份市场快照，**不能把 A 和 B 的挂单量相加**。盘口数量只反映观察时的挂单，实际成交以柜台回报为准。示例只检查本交易日且本机在 3 秒内收到的盘口。`depth.degraded` 为真时，部分来源尚未就绪或已经断线，其他来源仍可更新同一份盘口。

[完整脚本](examples/live_md_group.py) 同时监控多仓对应的买一量和空仓对应的卖一量，并提示行情降级或过期。设置好凭据后在仓库根目录运行 `python examples/live_md_group.py --symbol SHFE.rb2705`，请替换为自己的持仓合约。

### 可选的行情源测速

上面的策略无需调用测速接口。需要比较两路行情时，可在 `while api.wait_update()` 循环内按需读取最近 60 秒的统计结果。

```python
stats = group.get_latency_stats(symbol, window=60)
print("最近 60 秒可比切片", stats["matched"], "已结算切片", stats["closed"])
for name, result in stats["sources"].items():
    print(name, "独赢", result["callback_wins"], "次")
print("并列", stats["ties"], "次")
```

`depth.source` 是策略实时采用的来源，可能与回调最早的来源不同。用 `group.read_slices(symbol)` 查看逐片结果，`row.leaders` 给出回调最早的来源，`row.lag_us` 表示各路相对落后的微秒数。只需测速时，可用 `python examples/independent_md.py --source A B --symbol SHFE.rb2705 --seconds 60`，无需交易账户。

### 行情 API 速查

| 接口或选项 | 使用说明 |
| --- | --- |
| `attach(api)`、`detach()` | 单源和组都支持。退出 `with TqApi(...)` 时自动清理。一个源同时最多属于一个活动组 |
| `sub_market_data(symbols)`、`unsub_market_data(symbols)` | 默认 `wait_for="first_frame"` 等待首帧，开盘前可用 `wait_for="ack"` 只等订阅确认。单源和组可共享底层订阅 |
| `get_depth(symbol)` | 读取已创建的活引用。未订阅过或首次提交前校验失败的合约抛 `KeyError`。已提交后首帧超时会保留引用，重订时复用 |
| `md_a.read_frames()` | 读取 A 合并展示前的有效帧。创建源时需设置 `capture_capacity` 为 1–65536，默认 0 表示关闭记录 |
| `group.read_slices(symbol)` | 读取已结算切片的明细。与 `read_frames()` 分别维护游标 |
| `group.get_latency_stats(symbol, window=300)` | 查询最近 1–300 秒。`coverage` 是匹配率，`win_rate` 是独赢率，`p95_lag_us` 是相对落后的近似 95 分位数 |
| `TqMdGroup` 选项 | `profile="l1"` 比较一档，`"l5"` 比较五档。`match_window_ms=100` 控制匹配窗口，`tie_us=0` 只把回调时间相同的源视为并列 |

分页读取时，首次调用省略 `after`，随后将上一页的 `page.next_cursor` 作为 `after` 传入。`page.rows` 是本页记录，`page.lost` 是被覆盖的未读记录数。`limit` 默认 100，范围 1–2048。组重新订阅后重置切片游标。

### 开盘前订阅

在上面的实盘示例中，挂载组后可以先等前置确认。确认和首帧可能在同一次 `wait_update()` 中到达，因此返回时也要检查一次状态。

```python
depth = group.sub_market_data(symbol, wait_for="ack", timeout=10)
print("已确认的来源", group.native_status["symbols"][symbol]["acknowledged_sources"])
while depth.state != "live":
    if depth.state == "error":
        raise RuntimeError(depth.last_error)
    api.wait_update()
print(depth.datetime, depth.bid_price1, depth.ask_price1)
```

`md.sub_market_data()`、`group.sub_market_data()` 和启用账户行情后的 `api.sub_market_data()` 都支持这两个等待选项。批量订阅逐合约等待，组内每个合约至少有一路确认即可返回。首次确认后尚无行情时，`state` 为 `"subscribed"`，`seq` 为 0，价格为 NaN。之后也可用默认模式再订阅同一合约，等待同一引用进入 `live`。

上期所、能源中心、大商所和郑商所在合约夜盘从 21:00 开始且日历有效时，独立行情可识别 20:59 的集合竞价撮合快照。零成交快照也可能有最新价或单边挂单。前置可能在订阅时补发旧快照，请结合 `datetime` 判断行情新鲜度。

## 使用约束

### 订阅与连接

- 在同步代码中调用挂载、订退和柜台查询。不要在正在执行的协程中嵌套调用 `wait_update()`。不支持回测或在 `api.copy()` 副本上挂载独立行情。
- 单个合约返回 `Depth`，非空列表或元组按输入顺序返回引用列表。重复订阅复用对象。订阅默认等 30 秒，组内有一路可用即可返回该合约首帧。超时抛 `TqTimeoutError`，批量失败仅回滚本次新增订阅。
- 退订或断线后对象可能保留最后一帧，读取前检查 `state == "live"`。`seq` 可跳号，不能用它判断链路丢包。行情重连后自动恢复仍有效的订阅。
- 组重连后，若快照与断线前最后一帧一致，`state` 可以恢复为 `live`，`seq` 和原回调时间保持不变。用 `degraded` 和 `last_error` 查看其余来源是否恢复。
- **一个源配置多个地址只用于连接切换。** 并行测速要创建多个不同名称的源。`TqMultiAccount` 下查询、交易和账户行情要传 `account=acct`。
- 独立行情的 `trading_day`、`action_day` 保留前置原值。按交易日处理数据时用 `session_day`，按自然日用 `event_date`。部分大商所行情的 `trading_day` 为空，成功推断归属后 `session_day_inferred` 为真。`update_millisec` 保留原值，郑商所同秒内可能有多帧，判断更新请用 `seq`。

### 账户参数

| 参数 | 如何填写 |
| --- | --- |
| `account_id`、`password`、`front_broker` | 账号、密码、BrokerID，长度上限依次为 12、40、10 字节。交易账户的凭据必须为非空 ASCII，不含空字符 |
| `app_id`、`auth_code` | 交易账户必填的认证信息，非空 ASCII，上限分别为 32、16 字节 |
| `front_url`、`md_front_url` | 交易前置、行情前置。接受 `tcp://host:port`、逗号分隔字符串、列表或元组。IPv6 地址加方括号 |
| `timeout`、`flow_path` | 连接初始化超时默认 45 秒，范围 1–55 秒。流文件默认临时保存。需要保留时给每个账户或独立源指定不同根目录 |
| `library_path`、`md_library_path` | 自备交易库、行情库的路径。显式路径优先于 `TQCTP2_TRADER_LIBRARY`、`TQCTP2_MD_LIBRARY`，最后使用随包库 |
| `production_mode`、`user_product_info` | 前者默认 `True`，实际柜台环境由前置和账号决定。后者为可选 ASCII 产品标识，最多写入 10 字节 |
| `night_sessions` | 独立源可传 `{"20261211": "20261214"}`，明确指定夜盘起始日与归属交易日，替代自动日历。广期所夜盘日期规则仍待实盘核验 |

独立源首次订阅有夜盘的合约时，默认读取[天勤节假日文件](https://files.shinnytech.com/shinny_chinese_holiday.json)。可将环境变量 `TQ_CHINESE_HOLIDAY_URL` 设为自备文件的地址，例如 `file:///data/holidays.json`。文件应包含所覆盖年份的全部休市日，格式为 `YYYY-MM-DD` 字符串组成的 JSON 数组。显式传入 `night_sessions` 的源跳过自动日历。

TqSdk 也会读取这个环境变量。如果同一进程还要调用 `api.get_trading_calendar()`，请使用 HTTP 或 HTTPS 地址，TqSdk 3.10.6 的下载器不支持 `file://`。

### 交易与通知

使用原生 `api.insert_order()`、`api.cancel_order()`、`api.get_order()` 和 `api.get_trade()`。在快速开始的循环内观察已有订单即可验证回报。

```python
for order in api.get_order(account=acct).values():
    if api.is_changing(order, ["status", "volume_left", "last_msg"]):
        print(order.order_id, order.status, order.volume_left, order.last_msg)
```

- `FINISHED` 表示委托结束，也可能是撤单或拒单。结合 `volume_orign`、`volume_left`、`last_msg` 和成交记录判断。提交撤单后仍需等回报。
- FAK 部分成交后自动撤余、FOK 未成交自动撤单时，已获受理的订单会收到 328 确认。328 不代表成交，实际成交见 331 或 `get_trade()`。329 只用于主动撤单成功。
- 期货和期权支持投机报单。普通限价单当日有效，`advanced` 可选 `FAK` 或 `FOK`，郑商所期货不支持 FOK。市价单只支持郑商所、大商所和广期所的相应合约，大商所期权除外。中金所可使用 `limit_price="BEST"` 或 `"FIVELEVEL"`，不支持与 FOK 组合。
- 持仓按实时报价动态估值，手续费、保证金和已实现盈亏以柜台查询为准。`ctp_balance` 包含期权净市值，可能与 `balance` 不同。净仓为零仍可能同时持有多仓和空仓。
- `TqNotify(api)` 可读取本会话的交易通知。历史成交用 `get_trade()` 查询。交易断线后请重新建立会话并核对持仓和委托，策略订单 ID 不跨进程持久化。

上期所和能源中心的挂牌价差可用 `ctp_symbol()` 和 `md_symbol()` 转换写法。

```python
from tqsdk_ctp2 import ctp_symbol, md_symbol

spread = ctp_symbol("SHFE.au2610-au2704")
assert spread == "SHFE.SP au2610&au2704"
assert md_symbol(spread) == "SHFE.au2610-au2704"
```

## 柜台查询

挂载 `TqCtp2` 后可在 `api` 上调用下表中的五个扩展查询。把示例放在快速开始的 `with` 内、循环之前。请把 `TEST_SYMBOL` 设为可查询的普通期货合约。

```python
from tqsdk_ctp2 import Ctp2Error

symbol = os.environ["TEST_SYMBOL"]
try:
    rate = api.get_margin_rate_details(symbol, account=acct)
    print(rate["source_instrument"], rate["long_by_money"], rate["is_relative"])
    print(api.get_commission_rates(symbol, account=acct))
    print(api.get_position_details(symbol, account=acct))
except Ctp2Error as exc:
    print("柜台查询失败", exc)
```

| 接口 | 返回值或作用 |
| --- | --- |
| `api.get_margin_rates(symbol)` | 普通期货多、空投机保证金比例列表。不含每手固定金额，相对费率抛 `Ctp2Error` |
| `api.get_margin_rate_details(symbol)` | 保证金率明细，含按金额、按手、相对费率标志和来源合约 |
| `api.get_commission_rates(symbol)` | 开仓、平仓、平今手续费记录列表 |
| `api.get_order_commission_rates(symbol)` | 报单、撤单费用记录列表 |
| `api.get_position_details(symbol=None)` | 逐笔持仓列表，省略合约查全账户。无持仓返回 `[]` |
| `api.get_settlement_info(YYYYMMDD)` | TqSdk 原生历史结算单接口，日期传八位整数 |
| `acct.request_refresh()` | 登记一次持仓和资金复查，返回时结果可能尚未到达 |

费率记录可能按合约、品种、投保类型和投资单元分别返回。先检查 `scope`、`hedge_flag` 等字段，不要直接相加。明确的零费率与查询失败要分开处理。

## 常见问题

| 现象 | 先检查什么 |
| --- | --- |
| 无法导入 `TqCtpMd` 或 `TqMdGroup` | 用 `python -m pip show tqsdk-ctp2` 检查安装路径和版本。若安装的版本缺少接口，可从仓库根目录执行 `python -m pip install .` |
| 订阅超时或价格不动 | 检查前置、行情授权、合约和交易时段。对比订退前后 `md.native_status` 的 `sub_acks`、`unsub_acks` 和 `received`。即使前置已确认，休市合约也可能没有首帧 |
| 组有报价但可比切片为 0 | 查看 `depth.degraded`、`md_a.native_status` 和 `md_b.native_status`。一路就能提供盘口，测速需要两路都收到可比行情 |
| 成交后手数变了，金额还没变 | 手数先更新，持仓成本和资金分别等待柜台复查。查看 `pending_trade_costs`、`position_generation` 和 `funding_generation` |
| 估值缺失或下单受限 | 查看 `acct.native_status` 的 `missing_quotes`、`position_discrepancies` 和 `blocked_symbols`。核对柜台记录，受限合约仍可撤单 |

## 更多示例

以下脚本在仓库根目录运行。请使用有效的挂牌合约，并分开配置 SimNow 标准环境与 7×24 环境。

| 运行命令 | 用途 |
| --- | --- |
| `python examples/simnow.py --symbol CFFEX.TL2703` | 观察持仓、资金和通知 |
| `python examples/simnow_depth.py --symbol SHFE.au2702 SHFE.ag2702` | 批量订阅、退订与重订 |
| `python examples/live_md_group.py --symbol SHFE.rb2705` | 登录交易柜台并自动确认结算单，用聚合盘口监控多空持仓，不报单、不撤单 |
| `python examples/independent_md.py --source A B --symbol SHFE.rb2705 --seconds 60` | 只读采集并测速。只传 `--source A` 可观察单源 |
| `python examples/simnow_7x24_queries.py --trace` | 查询柜台费率及持仓明细，打印请求耗时 |
| `python examples/simnow_native.py` | 仅用 SimNow 凭据检查原生交易会话 |

[手动交易验收工具](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/integration/simnow_orders.py) 需要显式传入 `--execute`，会向 SimNow 提交模拟委托。

账户估值、行情聚合、查询流控与构建验证详见 [设计说明](design.md)。升级差异见 [更新日志](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/CHANGELOG.md)。

## 许可证

项目原创源码采用 [Apache License 2.0](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/LICENSE)。随包 CTP SDK 及相关资源保留厂商条款，详见 [NOTICE](https://github.com/pseudocodes/tqsdk-ctp2/blob/main/NOTICE)。
