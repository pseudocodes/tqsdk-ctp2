# tqsdk-ctp2

独立的 CTP 账户包，面向 TqSdk 3.10.6。**从 `tqsdk_ctp2` 导入 `TqCtp2`，从 `tqsdk` 导入 `TqApi` 和 `TqAuth`。** 无需修改或打补丁到 tqsdk-python。当前开发版支持标准单腿期货的投机限价报单、撤单、成交推送和持仓查询对账。

```python
import os
from tqsdk import TqApi, TqAuth
from tqsdk_ctp2 import TqCtp2

acct = TqCtp2(os.environ["SIMNOW_USER_0"], os.environ["SIMNOW_PASS_0"],
              "9999", "tcp://182.254.243.31:30002",
              "simnow_client_test", "0000000000000000")
with TqApi(account=acct, auth=TqAuth(os.environ["TQ_AUTH_USER"],
                                      os.environ["TQ_AUTH_PASS"])) as api:
    positions = api.get_position()
    print(acct.native_status["trading_day"], len(positions))
```

账户构造本身不会连接前置。TqApi 挂载时创建 Rust 工作线程，依次连接、认证、登录、确认结算单，查询全账户持仓、资金、委托和当日成交。它继续使用原版 TqApi 的快期登录、行情授权和策略风控。本包不要求 `tq_direct`，也不向快期绑定资金账号。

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

- 首版交易覆盖普通单腿期货。组合、第二腿、移仓、市价及其他未实现条件不会退化成普通限价单。资金、成本、冻结量仍采用柜台查询字段，尚未实现逐行情权益估值。
- 断线自动重连、跨进程持久化的策略订单 ID、交易单元和按合约费率查询待实现。新进程读取已有委托时使用柜台身份键。关闭 TqApi 不会自动替投资者撤单。
- 当前按账户发布完整状态，由 TqSdk 合并为对象更新；对高成交量账户的内存、吞吐及长时运行尚未压测。仅验收 SimNow 和离线回放，未在实盘验收。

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

[SimNow 持仓示例](examples/simnow.py) 默认只读，账户凭据从环境变量读取。[SimNow 交易验收脚本](examples/simnow_orders.py) 只有在显式传入 `--execute` 后才会下模拟单。打包测试无需运行此脚本。

## 已覆盖的交易行为

- SimNow 已验证限价报单、撤单、开平仓、成交消息及重新登录后的查仓。
- 离线柜台覆盖部分成交、重复回报、旧持仓查询、拒撤后重新撤单以及拒单。
