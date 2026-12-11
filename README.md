# tqsdk-ctp2

独立的 CTP 账户包，面向 TqSdk 3.10.6。**从 `tqsdk_ctp2` 导入 `TqCtp2`，从 `tqsdk` 导入 `TqApi` 和 `TqAuth`。** 无需修改或打补丁到 tqsdk-python。当前开发版支持单腿和交易所挂牌组合报单、撤单、成交推送、持仓对账及按交易日读取结算单。

## 从 PyPI 安装

当前项目尚未发布到 PyPI。首个正式版本发布后，可在标准 CPython 3.9–3.14 的虚拟环境中运行以下命令。pip 会安装依赖 `tqsdk==3.10.6` 并选择对应平台的 wheel，wheel 内已包含 CTP 6.7.13 动态库。

```sh
python -m pip install --index-url https://pypi.org/simple tqsdk-ctp2
python -c "from importlib.metadata import version; from tqsdk_ctp2 import TqCtp2; print(version('tqsdk-ctp2'))"
```

发布前，在已安装 Rust 的环境中，从当前仓库根目录运行 `python -m pip install .` 即可体验开发版。已有本地 wheel 时，见[安装与包内动态库](#安装与包内动态库)。

## SimNow 7x24 只读查询示例

下面的代码在一次登录中连续查多空保证金率、开平仓手续费、报撤单手续费和逐笔持仓。先在本机环境中设置 SimNow 凭据 `SIMNOW_USER_0`、`SIMNOW_PASS_0` 以及天勤凭据 `TQ_AUTH_USER`、`TQ_AUTH_PASS`。合约请换成当前挂牌的合约。示例按正常流程登录并确认结算，随后只调用查询接口，不发送报单或撤单请求。

```python
import os

from tqsdk import TqApi, TqAuth
from tqsdk_ctp2 import TqCtp2

acct = TqCtp2(
    account_id=os.environ["SIMNOW_USER_0"],
    password=os.environ["SIMNOW_PASS_0"],
    front_broker="9999",
    front_url="tcp://182.254.243.31:40001",
    app_id="simnow_client_test",
    auth_code="0000000000000000",
)
auth = TqAuth(os.environ["TQ_AUTH_USER"], os.environ["TQ_AUTH_PASS"])
symbol = "SHFE.cu2701"
order_symbol = "CFFEX.IF2701"

with TqApi(account=acct, auth=auth, debug=False, disable_print=True) as api:
    # 1. 多仓、空仓按金额保证金率。返回的小数用百分比显示。
    long_rate, short_rate = api.get_margin_rates(symbol, account=acct)
    print(f"{symbol} 多仓 {long_rate:.2%}，空仓 {short_rate:.2%}")

    # 2. 开仓、平仓、平今手续费。每行分别有按成交金额和按手数的两个分量。
    for row in api.get_commission_rates(symbol, account=acct):
        print(row["scope"], "开仓", row["open_by_money"], row["open_by_volume"],
              "平仓", row["close_by_money"], row["close_by_volume"],
              "平今", row["close_today_by_money"], row["close_today_by_volume"])

    # 3. 报单、撤单手续费。按柜台投保标志逐行读取，保留 ByVolume 和 ByTrade 两组值。
    for row in api.get_order_commission_rates(order_symbol, account=acct):
        print(row["hedge_flag"], "报单", row["order_by_volume"], row["order_by_trade"],
              "撤单", row["cancel_by_volume"], row["cancel_by_trade"])

    # 4. 省略合约查询全账户明细；传入 symbol 则只查该合约。无持仓时返回空列表。
    lots = api.get_position_details(account=acct)
    print("全账户持仓明细笔数", len(lots))
```

这些方法随 `TqCtp2` 挂载到当前 `api` 实例。单账户时可省略 `account=acct`，多账户时需显式指定。查询共用 1.1 秒间隔，调用之间无需自行 `sleep`。要查看每次查询的返回状态、耗时和实际 CTP 调用间隔，可运行[带计时的完整样例](examples/simnow_7x24_queries.py)。

如柜台要求填写用户端产品信息，可传关键字参数 `user_product_info="mydesk"`，默认为空字符串。认证请求和登录请求均填写同一个 `UserProductInfo`。CTP 6.7.13 的字段为 `char[11]`，只接受 ASCII 产品标识，最多写入前 10 字节并保留结尾的 `\0`，输入中的第一个 `\0` 结束字符串。账号、密码、AppID 和 AuthCode 仍按原规则校验。

账户构造本身不会连接前置。TqApi 挂载时创建 Rust 工作线程，依次连接、认证、登录、确认结算单，然后查询全账户持仓、资金、委托和当日成交。它继续使用原版 TqApi 的快期登录、行情授权和策略风控。本包不要求 `tq_direct`，也不向快期绑定资金账号。

## SimNow 持仓与通知示例

[simnow.py](examples/simnow.py) 默认只观察 `CFFEX.TL2703`，可用 `--symbol` 指定其他合约。它持有同一个 Position 活引用，在每次 `wait_update()` 返回后逐字段调用 `is_changing`；收到订单或成交消息时通过官方 `TqNotify` 读取。停止观察按 Ctrl-C。账户没有变化时不会重复打印相同手数。逐行情盈亏重估仍属于后续里程碑。

```python
from tqsdk import TqNotify

position = api.get_position(symbol)
notices = TqNotify(api)
while True:
    api.wait_update()
    for field in ("pos_long_today", "pos_long_his", "pos_short_today", "pos_short_his"):
        if api.is_changing(position, field):
            print(field, getattr(position, field))
    for notice in notices.get_notifies():
        print(notice["code"], notice["level"], notice["content"])
```

通知按 open-trade-gateway 的 CTP 实现放到 `rtn_data.data[].notify[唯一ID]`，与订单、成交和持仓在同一次发布中合并。包含 `type=MESSAGE`、level、code、session_id、content，并附本包的 order_id、symbol 和成交的 trade_id。328 表示下单成功，329 表示撤单成功，331 按本次实际成交手数通知；订单状态推断下单失败可返回 330。明确的柜台拒单或拒撤发送 WARNING 并保留柜台 ErrorID。只对本会话发出的交易请求通知；全账户历史仍可查询，但首查、重复推送及复查不会把历史成交重新播报。

## 报单与撤单

使用原版 `api.insert_order(..., account=acct)` 和 `api.cancel_order(order, account=acct)`。与 tqsdk-python 的其他账户一样，策略需要继续驱动 `wait_update()`。Rust 收到请求后调用 TraderApi 的 `req_order_insert` 或 `req_order_action`。支持 BUY/SELL、OPEN/CLOSE/CLOSETODAY 和限价 GFD、FAK、FOK。网关检查参数和字段长度，以柜台回报确认受理及最终状态。

| 事件 | 可见效果 |
|---|---|
| 发送报单 | 保留 TqSdk 的 order_id。根据登录的 FrontID、SessionID、MaxOrderRef 分配 CTP 报单引用，回报后补齐交易所单号。 |
| 确认成交 | 按每笔实际 Volume 变更实时今昨仓。成交身份在账户交易日内去重，重复推送和查询返回的同笔成交都不会重复记账。 |
| 部分成交 | `volume_left` 为原始手数减已确认成交手数。以订单累计成交和唯一成交累计的较大值核对，不将两者相加。成交早于订单时先记仓，等交易所单号关联后补齐委托归属。 |
| 撤单 | 使用已知 FrontID、SessionID、OrderRef 和合约发撤单。发送请求不会主动把订单标记结束。拒撤保留委托及余量；撤成后 `FINISHED` 仍保留未成交手数，且不改变持仓。 |
| 错误或断线 | 本地返回非零、异步拒单/拒撤会写入订单消息。未知结果不自动重发。失连会终止会话，应重新构造账户并核对当日柜台记录。 |

### 持仓复查与成交交错

首次初始化使用一轮完整查询。途中遇到回报会重取批次，同时确认已看见的成交在查询中可找到，并核对普通合约每个方向、投保类型、单元的开平累计。空末包、错误、请求号与超时分别处理。启动快照已包含的历史成交只登记身份。

运行期间，成交即时更新 `pos_long_today/his`、`pos_short_today/his`，汇总见 `pos_long/pos_short`。成功查询单独更新 `volume_long/short` 及柜台财务字段。**旧查询可以落后，不能覆盖实时手数。** 柜台成交查询新发现的一笔成交也走同一去重入口。查询期间有变动时追加复查；无新回报的连续两轮仍不一致，将相应合约列入 `acct.native_status["blocked_symbols"]`，禁止发新单，允许撤单。后续成功复查一致后恢复。可调用 `acct.request_refresh()` 请求一次完整复查，继续 `wait_update()` 直至 query_generation 推进。保留 `position_discrepancies` 和 `query_generation` 便于排查。

### 当前限制

- 报单使用投机标志，交易所与柜台决定具体合约可用的指令。资金、成本、冻结量仍采用柜台查询字段，尚未实现逐行情权益估值。
- 断线自动重连、跨进程持久化的策略订单 ID、交易单元配置待实现。新进程读取已有委托时使用柜台身份键。关闭 TqApi 不会自动替投资者撤单。
- 当前按账户发布完整状态，由 TqSdk 合并为对象更新；对高成交量账户的内存、吞吐及长时运行尚未压测。仅验收 SimNow 和离线回放，未在实盘验收。

### 组合、移仓与市价

通过原版 `api.insert_order(..., account=acct)` 提交。组合使用交易所挂牌合约的代码，价差限价允许零和负数。

| 指令 | 参数及行为 |
|---|---|
| 上期所、能源中心组合 | 可用 `offset_leg2="OPEN"`、`"CLOSE"` 或 `"CLOSETODAY"` 指定第二腿开平。 |
| 郑商所、大商所期货组合移仓 | 使用 `is_swap_order=True`。第一腿使用传入的方向和开平，柜台按移仓指令处理第二腿。 |
| 市价 | `limit_price=None` 使用 CTP AnyPrice 和 IOC。可用范围受 TqSdk、交易所、合约及柜台限制。 |
| 中金所一档、五档 | `limit_price="BEST"`、`"FIVELEVEL"` 分别映射到相应的 CTP 价格类型，使用 IOC，不支持 FOK。 |

对于两腿分别回报的组合，持仓按实际腿成交更新，父单剩余量取组合委托的柜台回报。单腿的成交量不会直接累计到父单上。已被持仓对账阻止开新单的腿也会阻止相应组合发新单。

已有 CTP 形态的代码可直接传给 API。若数据源提供 SHFE/INE 行情形态，先调用 `ctp_symbol`，让 TqSdk 在校验合约和权限时就使用正确的代码。

```python
from tqsdk_ctp2 import ctp_symbol, md_symbol

symbol = ctp_symbol("SHFE.au2610-au2704")  # SHFE.SP au2610&au2704
assert md_symbol(symbol) == "SHFE.au2610-au2704"
```

转换使用 TqSdk 3.10.6 的 [translator](https://github.com/shinnytech/tqsdk-python/blob/3.10.6/tqsdk/translator.py)。同品种前缀是 `SP`，跨品种是 `SPC`。其他交易所的挂牌代码保持原样。行情订阅和品种查询继续由上游处理。

### 从原版 TqApi 查询保证金率

`TqCtp2` 挂载时只给当前 `TqApi` 实例注册同步查询方法。保留 `from tqsdk import TqApi`，不需要额外账号、预下单或另一套 API。已有同名方法会保留，最后一个原生账户关闭时移除本包注册的方法。

```python
# 已使用 TqApi(account=acct, auth=...) 建立会话。在同步策略中调用。
long_rate, short_rate = api.get_margin_rates("SHFE.cu2701")
detail = api.get_margin_rate_details("SHFE.cu2701", account=acct)
```

`get_margin_rates(symbol, account=None)` 返回普通期货合约的投机多仓、空仓按金额保证金率，单位为小数。多账户时需指定已挂载的 `TqCtp2`。每次查询均使用该账户的 `ReqQryInstrumentMarginRate`，和持仓、结算单查询共用流控。不会因查询失败改用行情估算值。

明细另含 `long_by_volume`、`short_by_volume`（每手固定额）、`is_relative` 和 `source_instrument`（柜台回报的合约或品种）。两个按金额比例不能代表含固定额时的全部保证金占用。如果柜台明确标记 `IsRelative`，简洁接口会提示改查明细，明细保留柜台原值。该接口不推算期权卖方保证金或组合抵扣。

### 查询合约手续费、报撤单手续费和逐笔持仓

完整调用见[SimNow 7x24 只读查询示例](#simnow-7x24-只读查询示例)。若只关心一个合约，可用 `api.get_position_details("SHFE.cu2701", account=acct)` 缩小持仓明细的查询范围。

| 方法 | CTP 请求 | 返回值 |
|---|---|---|
| `get_commission_rates` | `ReqQryInstrumentCommissionRate` | 开仓、平仓、平今的 `open_*`、`close_*`、`close_today_*`。后缀 `by_money` 是成交金额比例，`by_volume` 是每手金额。 |
| `get_order_commission_rates` | `ReqQryInstrumentOrderCommRate` | `order_by_volume`、`cancel_by_volume`、`order_by_trade`、`cancel_by_trade` 分别对应柜台的 `OrderCommByVolume`、`OrderActionCommByVolume`、`OrderCommByTrade`、`OrderActionCommByTrade`。保留每行的投保标志。 |
| `get_position_details` | `ReqQryInvestorPositionDetail` | 柜台逐笔明细，包括合约、方向、投保标志、开仓日、成交号、数量、开仓价、平仓量、盈亏、保证金、投资单元和组合代码。省略合约时读取所选账户的全部明细，无持仓返回 `[]`。 |

三个方法均返回字典列表。手续费查询针对指定期货或挂牌期货组合。费率行的 `symbol` 是请求的合约，`instrument_id` 保留柜台实际返回的合约或品种，`scope` 对应 `contract` 或 `product`。不同业务类型、投保类别和投资单元的行分别保留，不应把各行直接相加。无匹配费率会抛出 `Ctp2Error`，柜台明确返回的零值保留为零。报撤单手续费的请求结构没有交易所字段。若回报的 `exchange_id` 为空，接口保留该原值，按天勤挂牌合约目录核验：合约级记录须确认具体代码唯一，品种级记录须确认该品种仅属一个交易所。无法唯一确认时抛出异常。

报撤单费率行另有 `resolved_exchange_id` 和 `exchange_id_source`，后者为 `ctp` 或 `tqsdk_contract_metadata`。未包含期权及做市商专用费率查询。

逐笔持仓按回报顺序返回，即使成交号相同也保留独立记录。`volume`、`close_volume`、`time_first_volume` 分别保留 CTP 同名字段的数量口径。查询不改动 `api.get_position()` 的实时汇总。每个 CTP 会话共用一个查询限流器。初始化和复查的持仓、资金、委托、成交，以及保证金率、手续费、持仓明细、结算单查询之间均至少间隔 1.1 秒；即使立即返回 -2 或 -3，重试也占用这个间隔。多个接口连用时无需自行 sleep。该间隔不作用于报单或撤单，也不协调其他会话或进程。收到查询末包后才交付结果，错误或超时不会返回半份明细。无效浮点值以 `None` 表示。

### 在 SimNow 7×24 连续查询

[只读样例](examples/simnow_7x24_queries.py) 固定连接 `tcp://182.254.243.31:40001`。从环境读取 `SIMNOW_USER_0`、`SIMNOW_PASS_0`、`TQ_AUTH_USER`、`TQ_AUTH_PASS`，通过原版 TqApi 调用四个同步查询。可以替换为当前挂牌的期货合约。

```sh
.venv/bin/python examples/simnow_7x24_queries.py --trace --symbol SHFE.cu2701 --order-symbol CFFEX.IF2701
```

样例不在调用之间 sleep。输出包含多空保证金率、两类费率的行数及首行数值、持仓明细的行数，不输出逐笔持仓或账号。某个查询失败时仍继续执行其余查询，进程以非零状态提示本轮未全部成功。

1. [Python 查询入口](python/tqsdk_ctp2/api_queries.py) 为每次调用分配 token，将命令交给原生会话，并通过 `wait_update` 等待对应的 future。
2. [会话状态机](src/state.rs) 在登录时初始创建一个单调时钟时间点 `next_query`。启动及复查的持仓、资金、委托和成交查询与[主动查询队列](src/queries.rs)共用它。主动查询只有在会话 Ready、无待处理复查、队首尚未发出且到达允许时间时才发送。
3. 调用 CTP 方法返回后，统一按 `Instant::now() + QUERY_INTERVAL` 计算下次允许时间。返回 0 表示本地受理，随后按请求号等待对应类型的回报和末包。返回 -2 或 -3 时保留任务，待下一窗口用新的请求号重试。其他非零返回、柜台错误或超时按查询结果处理。
4. 等待窗口期间，工作线程用 `crossbeam_channel::select!` 等待截止时间、命令和回调，仍可处理推送。回包完成后，Python 按 token 唤醒该调用。这个时钟只控制当前原生会话。

`SIMNOW_QUERY.elapsed_s` 是一次 Python 方法从调用到返回的耗时。`--trace` 打开原生查询跟踪，`CTP_QUERY.gap_us` 是在 [CTP 调用边界](src/gateway.rs) 用单调时钟测得的相邻请求起点间隔（微秒，首次为空），`rc` 是本地 CTP 返回码。它们不表示服务器收到请求时的时间，也不能用 `rc=0` 单独判断查询成功。

### 按交易日查询结算单

账户就绪后，在同步策略代码中调用 TqSdk 3.10.6 的 [get_settlement_info](https://github.com/shinnytech/tqsdk-python/blob/3.10.6/tqsdk/api.py#L1187-L1231)。参数是八位整数交易日，返回柜台原始文本，可继续交给上游解析器。

```python
from tqsdk.lib import parse_settlement_info

text = api.get_settlement_info(20261210, account=acct)
if text:
    statement = parse_settlement_info(text)
```

查询复用已登录会话，与资金持仓查询共用流控。按柜台序号拼接全部分片后统一解码，保留空格和换行。空结果返回空字符串；查询错误会抛出 `Ctp2Error`，可重试。同一次会话已成功查询的日期使用缓存。查询历史结算单不会再次发起结算确认。

## 安装与包内动态库

项目目前处于首次发布前的开发阶段。本地试构建使用同一个开发版本号。CTP API 的版本单独固定为 **6.7.13**。每个 wheel 包含对应平台的交易库和行情库，当前账户使用交易库，行情仍由 TqSdk 提供。

| wheel 目标平台 | 随包动态库 |
|---|---|
| macOS Intel（10.15+）、Apple Silicon（11+） | 两个保留签名及资源的 framework，包含 x86_64 和 arm64 |
| Linux x86_64（glibc） | 两个 x86-64 ELF 共享库 |
| Windows x86_64 | 两个 64 位 DLL |

在当前 Python 环境中安装本地 wheel 并检查路径。以下操作无需开盘、登录或交易。

```sh
python -m pip install "tqsdk==3.10.6"
python -m pip install --force-reinstall --no-index --no-deps --pre --find-links dist tqsdk-ctp2
python -c "from tqsdk_ctp2 import default_library; print(default_library()); print(default_library('md'))"
python scripts/check_wheel.py
```

路径从已安装的 Python 包推导，目录为 `tqsdk_ctp2/_vendor/6.7.13/`。若要使用自备的同版本交易库，可向 `TqCtp2` 传入 `library_path`，或设置 `TQCTP2_TRADER_LIBRARY`。显式参数优先，其次为环境变量，默认使用随包库。

## 从源码构建

在项目根目录使用 Rust 和 maturin 1.16 或更高的 1.x 版本。Cargo 从注册表获取锁定的 ctp2rs 绑定。构建脚本从本仓库 [vendor/ctp/6.7.13](vendor/ctp/6.7.13/) 中按 Rust 目标选择文件。两个 macOS 目标使用相同的厂商二进制。Linux 和 Windows 在对应的原生构建环境使用相同流程。

```sh
python scripts/build_wheel.py
python scripts/verify_wheels.py
python -m pip install "tqsdk==3.10.6"
python -m pip install --force-reinstall --no-index --no-deps --pre --find-links dist tqsdk-ctp2
python scripts/check_wheel.py
cargo test --locked --lib
python -m pip install pytest
python -m pytest -q tests
```

`scripts/check_wheel.py` 从安装包定位两个动态库并调用厂商的版本函数，不连接前置。离线端到端测试通过原版 TqApi、PyO3 和测试用 CTP 动态库验证报单、撤单、成交和持仓复查。此测试夹具在 macOS 和 Linux 使用 C++ 编译器及 Cargo 依赖中的 6.7.13 头文件。Windows 可运行相同的 wheel 加载检查。

[构建工作流](.github/workflows/build.yml) 为四个平台各构建一个 wheel，并在每个平台用标准 CPython 3.9–3.14 逐版安装和加载测试。main 运行另做一次 SimNow 启动检查。[发布工作流](.github/workflows/publish.yml) 在发布 GitHub Release 时复用同一提交的已验证产物。配置及演练方法见[打包与发布说明](scripts/PACKAGING.md)。

[SimNow 持仓示例](examples/simnow.py) 默认只读，账户凭据从环境变量读取。[手动交易验收工具](integration/simnow_orders.py) 与查询样例分开。仅当操作者在仓库根目录显式运行 `python -m integration.simnow_orders --execute` 时才会下模拟单。GitHub Actions 不调用此工具。

## 已覆盖的交易行为

- SimNow 已验证限价报单、撤单、开平仓、成交消息及重新登录后的查仓。
- 离线柜台覆盖部分成交、重复回报、旧查询、拒撤和拒单，以及组合第二腿、移仓、市场价格类型和分片结算单。新增指令尚未在 SimNow 或实盘验证。
