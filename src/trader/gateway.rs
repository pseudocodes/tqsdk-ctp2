//! CTP TraderApi implementation of the trader session driver.
use super::{book, orders, queries, Driver, Phase, RowKind, SpiEvent};
use crate::{
    common::{ch, txt, Config, FlowDir},
    market,
};
use crossbeam_channel::{Receiver, Sender};
use ctp2rs::{ffi::SetString, v1alpha1::*};
use serde_json::{json, Value};
use std::{cell::Cell, os::raw::c_char, path::Path, time::Instant};

fn flag(x: c_char) -> String {
    if x == 0 {
        String::new()
    } else {
        ch(x).to_string()
    }
}
fn err(e: Option<&CThostFtdcRspInfoField>) -> i32 {
    e.map_or(0, |r| r.ErrorID)
}
fn num(x: f64) -> Option<f64> {
    (x.is_finite() && x.abs() < 1e300).then_some(x)
}

fn order_row(r: &CThostFtdcOrderField) -> Value {
    let submit_status = if r.OrderSubmitStatus == THOST_FTDC_OSS_Accepted {
        "accepted"
    } else if r.OrderSubmitStatus == THOST_FTDC_OSS_InsertRejected {
        "rejected"
    } else {
        ""
    };
    json!({
        "exchange":txt(&r.ExchangeID),"instrument":txt(&r.InstrumentID),"sys_id":txt(&r.OrderSysID),
        "day":txt(&r.TradingDay),"front":r.FrontID,"session":r.SessionID,"reference":txt(&r.OrderRef),"direction":ch(r.Direction),
        "unit":txt(&r.InvestUnitID),"hedge":flag(r.CombHedgeFlag[0]),
        "offset":ch(r.CombOffsetFlag[0]),"offset2":ch(r.CombOffsetFlag[1]),"swap":r.IsSwapOrder != 0,"status":ch(r.OrderStatus),"price":num(r.LimitPrice),
        "submit_status":submit_status,
        "volume":r.VolumeTotalOriginal,"left":r.VolumeTotal,"traded":r.VolumeTraded,
        "price_type":ch(r.OrderPriceType),"time_condition":ch(r.TimeCondition),"volume_condition":ch(r.VolumeCondition),
        "date":txt(&r.InsertDate),"time":txt(&r.InsertTime),"msg":txt(&r.StatusMsg)
    })
}
fn trade_row(r: &CThostFtdcTradeField) -> Value {
    json!({
        "exchange":txt(&r.ExchangeID),"instrument":txt(&r.InstrumentID),"sys_id":txt(&r.OrderSysID),
        "day":txt(&r.TradingDay),"unit":txt(&r.InvestUnitID),"hedge":ch(r.HedgeFlag),"trade":txt(&r.TradeID),"direction":ch(r.Direction),"offset":ch(r.OffsetFlag),
        "volume":r.Volume,"price":num(r.Price),"date":txt(&r.TradeDate),"time":txt(&r.TradeTime)
    })
}
struct Spi {
    events: Sender<SpiEvent>,
    broker: String,
    investor: String,
}
impl Spi {
    fn broker_matches(&self, broker: &[c_char]) -> bool {
        let broker = txt(broker);
        broker.is_empty() || broker == self.broker
    }
    fn fee_scope_matches(&self, broker: &[c_char], range: c_char, investor: &[c_char]) -> bool {
        self.broker_matches(broker)
            && (range != THOST_FTDC_IR_Single || txt(investor) == self.investor)
    }
    fn send(&self, e: SpiEvent) {
        let _ = self.events.send(e);
    }
}
macro_rules! reply {
    ($method:ident,$ty:ty,$phase:ident,$convert:expr) => {
        fn $method(
            &mut self,
            row: Option<&$ty>,
            e: Option<&CThostFtdcRspInfoField>,
            id: i32,
            last: bool,
        ) {
            self.send(SpiEvent::Reply(
                Phase::$phase,
                id,
                last,
                err(e),
                row.map($convert),
            ));
        }
    };
}
impl TraderSpi for Spi {
    fn on_front_connected(&mut self) {
        self.send(SpiEvent::Connected);
    }
    fn on_front_disconnected(&mut self, n: i32) {
        self.send(SpiEvent::Disconnected(n));
    }
    fn on_rsp_error(&mut self, e: Option<&CThostFtdcRspInfoField>, id: i32, _: bool) {
        self.send(SpiEvent::Error(id, err(e)));
    }
    fn on_rtn_trade(&mut self, t: Option<&CThostFtdcTradeField>) {
        if let Some(r) = t {
            self.send(SpiEvent::Trade(trade_row(r)));
        }
    }
    fn on_rtn_order(&mut self, t: Option<&CThostFtdcOrderField>) {
        if let Some(r) = t {
            self.send(SpiEvent::Order(order_row(r)));
        }
    }
    fn on_rsp_order_insert(
        &mut self,
        r: Option<&CThostFtdcInputOrderField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        _: bool,
    ) {
        if err(e) != 0 {
            self.send(SpiEvent::Reject(
                id,
                r.map(|v| txt(&v.OrderRef)).unwrap_or_default(),
                false,
                err(e),
                e.map(|x| txt(&x.ErrorMsg)).unwrap_or_default(),
            ));
        }
    }
    fn on_err_rtn_order_insert(
        &mut self,
        r: Option<&CThostFtdcInputOrderField>,
        e: Option<&CThostFtdcRspInfoField>,
    ) {
        if let Some(v) = r {
            self.send(SpiEvent::Reject(
                v.RequestID,
                txt(&v.OrderRef),
                false,
                err(e),
                e.map(|x| txt(&x.ErrorMsg)).unwrap_or_default(),
            ));
        }
    }
    fn on_rsp_order_action(
        &mut self,
        r: Option<&CThostFtdcInputOrderActionField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        _: bool,
    ) {
        if err(e) != 0 {
            self.send(SpiEvent::Reject(
                id,
                r.map(|v| txt(&v.OrderRef)).unwrap_or_default(),
                true,
                err(e),
                e.map(|x| txt(&x.ErrorMsg)).unwrap_or_default(),
            ));
        }
    }
    fn on_err_rtn_order_action(
        &mut self,
        r: Option<&CThostFtdcOrderActionField>,
        e: Option<&CThostFtdcRspInfoField>,
    ) {
        if let Some(v) = r {
            self.send(SpiEvent::Reject(
                v.RequestID,
                txt(&v.OrderRef),
                true,
                err(e),
                e.map(|x| txt(&x.ErrorMsg)).unwrap_or_default(),
            ));
        }
    }
    reply!(
        on_rsp_authenticate,
        CThostFtdcRspAuthenticateField,
        Authenticate,
        |_| Value::Null
    );
    reply!(
        on_rsp_user_login,
        CThostFtdcRspUserLoginField,
        Login,
        |r| json!({"day":txt(&r.TradingDay),"front":r.FrontID,"session":r.SessionID,"max_ref":txt(&r.MaxOrderRef)})
    );
    reply!(
        on_rsp_settlement_info_confirm,
        CThostFtdcSettlementInfoConfirmField,
        Settlement,
        |_| Value::Null
    );
    reply!(
        on_rsp_qry_investor_position,
        CThostFtdcInvestorPositionField,
        Positions,
        |r| json!({
            "exchange":txt(&r.ExchangeID),"instrument":txt(&r.InstrumentID),"direction":ch(r.PosiDirection),
            "hedge":ch(r.HedgeFlag),"unit":txt(&r.InvestUnitID),"date":ch(r.PositionDate),
            "opened":r.OpenVolume,"closed":r.CloseVolume,"quantity":r.Position,"today":r.TodayPosition,"yd":r.YdPosition,"margin":num(r.UseMargin),
            "open_cost":num(r.OpenCost),"position_cost":num(r.PositionCost),"position_profit":num(r.PositionProfit),
            "long_frozen":r.LongFrozen,"short_frozen":r.ShortFrozen,"strike_frozen":r.StrikeFrozen,
            "close_profit":num(r.CloseProfit)
        })
    );
    fn on_rsp_qry_broker_trading_params(
        &mut self,
        row: Option<&CThostFtdcBrokerTradingParamsField>,
        error: Option<&CThostFtdcRspInfoField>,
        id: i32,
        last: bool,
    ) {
        let row = row
            .filter(|r| {
                self.broker_matches(&r.BrokerID)
                    && (txt(&r.InvestorID).is_empty() || txt(&r.InvestorID) == self.investor)
                    && matches!(txt(&r.CurrencyID).as_str(), "" | "CNY")
            })
            .map(|r| json!({"algorithm":flag(r.Algorithm)}));
        self.send(SpiEvent::Reply(
            Phase::TradingParams,
            id,
            last,
            err(error),
            row,
        ));
    }
    reply!(
        on_rsp_qry_trading_account,
        CThostFtdcTradingAccountField,
        Funds,
        |r| json!({
            "currency":txt(&r.CurrencyID),"pre_balance":num(r.PreBalance),
            "static_balance":num(r.PreBalance-r.PreCredit-r.PreMortgage+r.Mortgage-r.Withdraw+r.Deposit),"ctp_balance":num(r.Balance),
            "ctp_available":num(r.Available),"deposit":num(r.Deposit),"withdraw":num(r.Withdraw),
            "margin":num(r.CurrMargin),"frozen_margin":num(r.FrozenMargin),"commission":num(r.Commission),
            "frozen_commission":num(r.FrozenCommission),"frozen_premium":num(r.FrozenCash),
            "premium":num(r.CashIn),"close_profit":num(r.CloseProfit),"position_profit":num(r.PositionProfit),
            "market_value":num(r.OptionValue)
        })
    );
    reply!(on_rsp_qry_order, CThostFtdcOrderField, Orders, order_row);
    fn on_rsp_qry_instrument_margin_rate(
        &mut self,
        row: Option<&CThostFtdcInstrumentMarginRateField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        last: bool,
    ) {
        let row = row
            .filter(|r| {
                r.HedgeFlag == THOST_FTDC_HF_Speculation
                    && self.fee_scope_matches(&r.BrokerID, r.InvestorRange, &r.InvestorID)
            })
            .map(|r| queries::MarginRow {
                exchange: txt(&r.ExchangeID),
                instrument: txt(&r.InstrumentID),
                rates: [
                    r.LongMarginRatioByMoney,
                    r.ShortMarginRatioByMoney,
                    r.LongMarginRatioByVolume,
                    r.ShortMarginRatioByVolume,
                ],
                relative: r.IsRelative != 0,
            });
        self.send(SpiEvent::Margin(id, last, err(e), row));
    }
    fn on_rsp_qry_instrument_commission_rate(
        &mut self,
        row: Option<&CThostFtdcInstrumentCommissionRateField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        last: bool,
    ) {
        let row=row.filter(|r|self.fee_scope_matches(&r.BrokerID,r.InvestorRange,&r.InvestorID)).map(|r|json!({
            "exchange_id":txt(&r.ExchangeID),"instrument_id":txt(&r.InstrumentID),
            "investor_range":flag(r.InvestorRange),"investor_id":txt(&r.InvestorID),"broker_id":txt(&r.BrokerID),"invest_unit_id":txt(&r.InvestUnitID),"biz_type":flag(r.BizType),
            "open_by_money":num(r.OpenRatioByMoney),"open_by_volume":num(r.OpenRatioByVolume),
            "close_by_money":num(r.CloseRatioByMoney),"close_by_volume":num(r.CloseRatioByVolume),
            "close_today_by_money":num(r.CloseTodayRatioByMoney),"close_today_by_volume":num(r.CloseTodayRatioByVolume)
        }));
        self.send(SpiEvent::Records(
            RowKind::Commission,
            id,
            last,
            err(e),
            row,
        ));
    }
    fn on_rsp_qry_instrument_order_comm_rate(
        &mut self,
        row: Option<&CThostFtdcInstrumentOrderCommRateField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        last: bool,
    ) {
        let row=row.filter(|r|self.fee_scope_matches(&r.BrokerID,r.InvestorRange,&r.InvestorID)).map(|r|json!({
            "exchange_id":txt(&r.ExchangeID),"instrument_id":txt(&r.InstrumentID),
            "investor_range":flag(r.InvestorRange),"investor_id":txt(&r.InvestorID),"broker_id":txt(&r.BrokerID),"invest_unit_id":txt(&r.InvestUnitID),"hedge_flag":flag(r.HedgeFlag),
            "order_by_volume":num(r.OrderCommByVolume),"cancel_by_volume":num(r.OrderActionCommByVolume),
            "order_by_trade":num(r.OrderCommByTrade),"cancel_by_trade":num(r.OrderActionCommByTrade)
        }));
        self.send(SpiEvent::Records(
            RowKind::OrderCommission,
            id,
            last,
            err(e),
            row,
        ));
    }
    fn on_rsp_qry_investor_position_detail(
        &mut self,
        row: Option<&CThostFtdcInvestorPositionDetailField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        last: bool,
    ) {
        let row = row.filter(|r| {
            let investor = txt(&r.InvestorID);
            self.broker_matches(&r.BrokerID) && (investor.is_empty() || investor == self.investor)
        }).map(|r| json!({
            "exchange_id":txt(&r.ExchangeID),"instrument_id":txt(&r.InstrumentID),"comb_instrument_id":txt(&r.CombInstrumentID),
            "broker_id":txt(&r.BrokerID),"investor_id":txt(&r.InvestorID),
            "direction":if r.Direction == THOST_FTDC_D_Buy { Some("BUY") }
                        else if r.Direction == THOST_FTDC_D_Sell { Some("SELL") } else { None },
            "hedge_flag":flag(r.HedgeFlag),"open_date":txt(&r.OpenDate),"trade_id":txt(&r.TradeID),
            "volume":r.Volume,"open_price":num(r.OpenPrice),"trading_day":txt(&r.TradingDay),
            "settlement_id":r.SettlementID,"trade_type":flag(r.TradeType),
            "close_profit_by_date":num(r.CloseProfitByDate),"close_profit_by_trade":num(r.CloseProfitByTrade),
            "position_profit_by_date":num(r.PositionProfitByDate),"position_profit_by_trade":num(r.PositionProfitByTrade),
            "margin":num(r.Margin),"exchange_margin":num(r.ExchMargin),
            "margin_rate_by_money":num(r.MarginRateByMoney),"margin_rate_by_volume":num(r.MarginRateByVolume),
            "last_settlement_price":num(r.LastSettlementPrice),"settlement_price":num(r.SettlementPrice),
            "close_volume":r.CloseVolume,"close_amount":num(r.CloseAmount),"time_first_volume":r.TimeFirstVolume,
            "invest_unit_id":txt(&r.InvestUnitID),"spec_posi_type":flag(r.SpecPosiType)
        }));
        self.send(SpiEvent::Records(
            RowKind::PositionDetails,
            id,
            last,
            err(e),
            row,
        ));
    }
    fn on_rsp_qry_settlement_info(
        &mut self,
        row: Option<&CThostFtdcSettlementInfoField>,
        e: Option<&CThostFtdcRspInfoField>,
        id: i32,
        last: bool,
    ) {
        let part = row.map(|r| queries::Part {
            day: txt(&r.TradingDay),
            seq: r.SequenceNo,
            content: r
                .Content
                .iter()
                .take_while(|&&b| b != 0)
                .map(|&b| b as u8)
                .collect(),
        });
        self.send(SpiEvent::Statement(id, last, err(e), part));
    }
    reply!(on_rsp_qry_trade, CThostFtdcTradeField, Trades, trade_row);
}
struct Gateway<'a> {
    market: Option<market::Link>,
    api: TraderApi,
    cfg: &'a Config,
    // Enabled only for diagnostics. No account, contract, payload or credentials are logged.
    previous_query: Option<Cell<Option<Instant>>>,
}
impl Gateway<'_> {
    fn trace_query(&self, name: &str, id: i32, issue: impl FnOnce() -> i32) -> i32 {
        let Some(previous) = &self.previous_query else {
            return issue();
        };
        let start = Instant::now();
        let prior = previous.replace(Some(start));
        let rc = issue();
        let gap = prior.map(|t| start.duration_since(t).as_micros());
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr().lock(),
            "CTP_QUERY {}",
            json!({"method":name,"id":id,"gap_us":gap,"rc":rc})
        );
        rc
    }
}
impl Driver for Gateway<'_> {
    fn market(&self) -> Option<&market::Link> {
        self.market.as_ref()
    }
    fn records(&self, kind: RowKind, exchange: &str, instrument: &str, id: i32) -> i32 {
        macro_rules! request {
            ($ty:ty) => {{
                let mut q = <$ty>::default();
                q.BrokerID.set_str(&self.cfg.broker);
                q.InvestorID.set_str(&self.cfg.user);
                q.InstrumentID.set_str(instrument);
                q
            }};
        }
        match kind {
            RowKind::Commission => {
                let mut q = request!(CThostFtdcQryInstrumentCommissionRateField);
                q.ExchangeID.set_str(exchange);
                self.trace_query("req_qry_instrument_commission_rate", id, || {
                    self.api.req_qry_instrument_commission_rate(&mut q, id)
                })
            }
            RowKind::OrderCommission => {
                // In 6.7.13 this request has no ExchangeID. Match the exchange on replies.
                let mut q = request!(CThostFtdcQryInstrumentOrderCommRateField);
                self.trace_query("req_qry_instrument_order_comm_rate", id, || {
                    self.api.req_qry_instrument_order_comm_rate(&mut q, id)
                })
            }
            RowKind::PositionDetails => {
                let mut q = request!(CThostFtdcQryInvestorPositionDetailField);
                q.ExchangeID.set_str(exchange);
                self.trace_query("req_qry_investor_position_detail", id, || {
                    self.api.req_qry_investor_position_detail(&mut q, id)
                })
            }
        }
    }
    fn margin(&self, exchange: &str, instrument: &str, id: i32) -> i32 {
        let mut q = CThostFtdcQryInstrumentMarginRateField::default();
        q.BrokerID.set_str(&self.cfg.broker);
        q.InvestorID.set_str(&self.cfg.user);
        q.ExchangeID.set_str(exchange);
        q.InstrumentID.set_str(instrument);
        q.HedgeFlag = THOST_FTDC_HF_Speculation;
        self.trace_query("req_qry_instrument_margin_rate", id, || {
            self.api.req_qry_instrument_margin_rate(&mut q, id)
        })
    }
    fn statement(&self, date: u32, id: i32) -> i32 {
        let mut q = CThostFtdcQrySettlementInfoField::default();
        q.BrokerID.set_str(&self.cfg.broker);
        q.InvestorID.set_str(&self.cfg.user);
        q.TradingDay.set_str(&date.to_string());
        self.trace_query("req_qry_settlement_info", id, || {
            self.api.req_qry_settlement_info(&mut q, id)
        })
    }
    fn place(&self, p: &Value, reference: &str, id: i32) -> Result<i32, String> {
        let mut q = orders::input(p, self.cfg, reference, id)?;
        Ok(self.api.req_order_insert(&mut q, id))
    }
    fn cancel(&self, o: &Value, id: i32) -> Result<i32, String> {
        use book::{n, s};
        if s(o, "reference").is_empty() {
            return Err("missing CTP cancellation identity".into());
        }
        let mut a = CThostFtdcInputOrderActionField::default();
        a.BrokerID.set_str(&self.cfg.broker);
        a.InvestorID.set_str(&self.cfg.user);
        a.UserID.set_str(&self.cfg.user);
        a.ExchangeID.set_str(s(o, "exchange"));
        a.InstrumentID.set_str(s(o, "instrument"));
        a.FrontID = n(o, "front") as _;
        a.SessionID = n(o, "session") as _;
        a.OrderRef.set_str(s(o, "reference"));
        a.ActionFlag = THOST_FTDC_AF_Delete;
        a.OrderActionRef = id;
        a.RequestID = id;
        Ok(self.api.req_order_action(&mut a, id))
    }
    fn request(&self, p: Phase, id: i32) -> i32 {
        let c = self.cfg;
        let api = &self.api;
        macro_rules! query {
            ($ty:ty,$method:ident) => {{
                let mut q = <$ty>::default();
                q.BrokerID.set_str(&c.broker);
                q.InvestorID.set_str(&c.user);
                if p.query() {
                    self.trace_query(stringify!($method), id, || api.$method(&mut q, id))
                } else {
                    api.$method(&mut q, id)
                }
            }};
        }
        match p {
            Phase::Authenticate => {
                let mut q = CThostFtdcReqAuthenticateField::default();
                q.BrokerID.set_str(&c.broker);
                q.UserID.set_str(&c.user);
                q.UserProductInfo = c.user_product_info;
                q.AppID.set_str(&c.app);
                q.AuthCode.set_str(&c.code);
                api.req_authenticate(&mut q, id)
            }
            Phase::Login => {
                let mut q = CThostFtdcReqUserLoginField::default();
                q.BrokerID.set_str(&c.broker);
                q.UserID.set_str(&c.user);
                q.Password.set_str(&c.password);
                q.UserProductInfo = c.user_product_info;
                api.req_user_login(&mut q, id)
            }
            Phase::Settlement => query!(
                CThostFtdcSettlementInfoConfirmField,
                req_settlement_info_confirm
            ),
            Phase::Positions => query!(
                CThostFtdcQryInvestorPositionField,
                req_qry_investor_position
            ),
            Phase::Funds => query!(CThostFtdcQryTradingAccountField, req_qry_trading_account),
            Phase::TradingParams => {
                let mut q = CThostFtdcQryBrokerTradingParamsField::default();
                q.BrokerID.set_str(&c.broker);
                q.InvestorID.set_str(&c.user);
                q.CurrencyID.set_str("CNY");
                self.trace_query("req_qry_broker_trading_params", id, || {
                    api.req_qry_broker_trading_params(&mut q, id)
                })
            }
            Phase::Orders => query!(CThostFtdcQryOrderField, req_qry_order),
            Phase::Trades => query!(CThostFtdcQryTradeField, req_qry_trade),
            _ => unreachable!(),
        }
    }
}
pub fn run(
    c: Config,
    quit: &Receiver<()>,
    out: &Sender<Value>,
    commands: &Receiver<Value>,
    market: Option<market::Link>,
) -> Result<(), String> {
    if !Path::new(&c.library).is_file() {
        return Err("CTP trader library not found; set TQCTP2_TRADER_LIBRARY".into());
    }
    let flow = FlowDir::trader(c.flow_path.as_deref())?;
    let (tx, rx) = crossbeam_channel::unbounded();
    // Drop order matters: API unregisters/releases the C++ SPI trampoline before the owning Box.
    let mut spi = Box::new(Spi {
        events: tx,
        broker: c.broker.clone(),
        investor: c.user.clone(),
    });
    let api = TraderApi::create_api(&c.library, &flow.path, c.production);
    if api.api_ptr.is_null() {
        return Err("CTP trader creation returned null".into());
    }
    api.register_spi(&mut *spi as *mut dyn TraderSpi);
    for front in &c.fronts {
        api.register_front(front);
    }
    api.subscribe_private_topic(THOST_TE_RESUME_TYPE::THOST_TERT_QUICK, 1);
    api.subscribe_public_topic(THOST_TE_RESUME_TYPE::THOST_TERT_QUICK);
    api.init();
    let driver = Gateway {
        market,
        api,
        cfg: &c,
        previous_query: (std::env::var("TQCTP2_TRACE_QUERIES").as_deref() == Ok("1"))
            .then(|| Cell::new(None)),
    };
    super::drive(
        &driver,
        &rx,
        quit,
        out,
        commands,
        c.timeout,
        super::QUERY_POLL,
    )
}
