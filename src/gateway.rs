use crate::{
    state::{self, Driver, Phase, SpiEvent},
    Config,
};
use crossbeam_channel::{Receiver, Sender};
use ctp2rs::{
    ffi::{gb18030_cstr_i8_to_str, SetString},
    v1alpha1::*,
};
use serde_json::{json, Value};
use std::{os::raw::c_char, path::Path, time::Duration};

fn txt(b: &[c_char]) -> String {
    gb18030_cstr_i8_to_str(b)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}
fn ch(x: c_char) -> String {
    (x as u8 as char).to_string()
}
fn err(e: Option<&CThostFtdcRspInfoField>) -> i32 {
    e.map_or(0, |r| r.ErrorID)
}
fn num(x: f64) -> Option<f64> {
    (x.is_finite() && x.abs() < 1e300).then_some(x)
}

fn order_row(r: &CThostFtdcOrderField) -> Value {
    json!({
        "exchange":txt(&r.ExchangeID),"instrument":txt(&r.InstrumentID),"sys_id":txt(&r.OrderSysID),
        "day":txt(&r.TradingDay),"front":r.FrontID,"session":r.SessionID,"reference":txt(&r.OrderRef),"direction":ch(r.Direction),
        "offset":ch(r.CombOffsetFlag[0]),"status":ch(r.OrderStatus),"price":num(r.LimitPrice),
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
struct Spi(Sender<SpiEvent>);
impl Spi {
    fn send(&self, e: SpiEvent) {
        let _ = self.0.send(e);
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
            "long_frozen":r.LongFrozen,"short_frozen":r.ShortFrozen
        })
    );
    reply!(
        on_rsp_qry_trading_account,
        CThostFtdcTradingAccountField,
        Funds,
        |r| json!({
            "currency":txt(&r.CurrencyID),"pre_balance":num(r.PreBalance),"ctp_balance":num(r.Balance),
            "ctp_available":num(r.Available),"deposit":num(r.Deposit),"withdraw":num(r.Withdraw),
            "margin":num(r.CurrMargin),"frozen_margin":num(r.FrozenMargin),"commission":num(r.Commission),
            "frozen_commission":num(r.FrozenCommission),"frozen_premium":num(r.FrozenCash),
            "premium":num(r.CashIn),"close_profit":num(r.CloseProfit),"position_profit":num(r.PositionProfit),
            "market_value":num(r.OptionValue)
        })
    );
    reply!(on_rsp_qry_order, CThostFtdcOrderField, Orders, order_row);
    reply!(on_rsp_qry_trade, CThostFtdcTradeField, Trades, trade_row);
}
struct Gateway<'a> {
    api: TraderApi,
    cfg: &'a Config,
}
impl Driver for Gateway<'_> {
    fn place(&self, p: &Value, reference: &str, id: i32) -> Result<i32, String> {
        use crate::book::s;
        let mut q = CThostFtdcInputOrderField::default();
        for (field, cap) in [
            (s(p, "exchange_id"), q.ExchangeID.len()),
            (s(p, "instrument_id"), q.InstrumentID.len()),
        ] {
            if field.is_empty()
                || !field.is_ascii()
                || field.as_bytes().contains(&0)
                || field.len() >= cap
            {
                return Err("invalid CTP symbol".into());
            }
        }
        if p.get("offset_leg2").is_some()
            || p["is_swap_order"] == true
            || s(p, "instrument_id").contains('&')
        {
            return Err("combination orders not supported".into());
        }
        if s(p, "instrument_class") != "FUTURE" {
            return Err("this backend supports ordinary futures only".into());
        }
        if s(p, "price_type") != "LIMIT" {
            return Err("only LIMIT orders are supported".into());
        }
        q.LimitPrice = p["limit_price"]
            .as_f64()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("invalid limit price")?;
        q.VolumeTotalOriginal = p["volume"]
            .as_i64()
            .and_then(|x| i32::try_from(x).ok())
            .filter(|x| *x > 0)
            .ok_or("invalid quantity")?;
        q.RequestID = id;
        q.Direction = match s(p, "direction") {
            "BUY" => b'0',
            "SELL" => b'1',
            _ => return Err("invalid direction".into()),
        } as _;
        q.CombOffsetFlag[0] = match s(p, "offset") {
            "OPEN" => b'0',
            "CLOSE" => b'1',
            "CLOSETODAY" => b'3',
            _ => return Err("invalid offset".into()),
        } as _;
        (q.TimeCondition, q.VolumeCondition) =
            match (s(p, "time_condition"), s(p, "volume_condition")) {
                ("GFD", "ANY") => (b'3' as _, b'1' as _),
                ("IOC", "ANY") => (b'1' as _, b'1' as _),
                ("IOC", "ALL") => (b'1' as _, b'3' as _),
                _ => return Err("unsupported order conditions".into()),
            };
        q.MinVolume = if q.VolumeCondition as u8 == b'3' {
            q.VolumeTotalOriginal
        } else {
            1
        };
        q.BrokerID.set_str(&self.cfg.broker);
        q.InvestorID.set_str(&self.cfg.user);
        q.UserID.set_str(&self.cfg.user);
        q.ExchangeID.set_str(s(p, "exchange_id"));
        q.InstrumentID.set_str(s(p, "instrument_id"));
        q.OrderRef.set_str(reference);
        q.OrderPriceType = b'2' as _;
        q.CombHedgeFlag[0] = b'1' as _;
        q.ContingentCondition = b'1' as _;
        q.ForceCloseReason = b'0' as _;
        Ok(self.api.req_order_insert(&mut q, id))
    }
    fn cancel(&self, o: &Value, id: i32) -> Result<i32, String> {
        use crate::book::{n, s};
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
        a.ActionFlag = b'0' as _;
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
                api.$method(&mut q, id)
            }};
        }
        match p {
            Phase::Authenticate => {
                let mut q = CThostFtdcReqAuthenticateField::default();
                q.BrokerID.set_str(&c.broker);
                q.UserID.set_str(&c.user);
                q.AppID.set_str(&c.app);
                q.AuthCode.set_str(&c.code);
                api.req_authenticate(&mut q, id)
            }
            Phase::Login => {
                let mut q = CThostFtdcReqUserLoginField::default();
                q.BrokerID.set_str(&c.broker);
                q.UserID.set_str(&c.user);
                q.Password.set_str(&c.password);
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
) -> Result<(), String> {
    if !Path::new(&c.library).is_file() {
        return Err("CTP trader library not found; set TQCTP2_TRADER_LIBRARY".into());
    }
    // Fresh private flow per session. QUICK + full queries; never infer historical fills from QUICK.
    let flow = tempfile::Builder::new()
        .prefix("tqctp2-flow-")
        .tempdir()
        .map_err(|_| "cannot create CTP flow directory")?;
    let flow_name = format!("{}/", flow.path().display());
    let (tx, rx) = crossbeam_channel::unbounded();
    // Drop order matters: API unregisters/releases the C++ SPI trampoline before the owning Box.
    let mut spi = Box::new(Spi(tx));
    let api = TraderApi::create_api(&c.library, &flow_name, c.production);
    if api.api_ptr.is_null() {
        return Err("CTP trader creation returned null".into());
    }
    api.register_spi(&mut *spi as *mut dyn TraderSpi);
    api.register_front(&c.front);
    api.subscribe_private_topic(THOST_TE_RESUME_TYPE::THOST_TERT_QUICK, 1);
    api.subscribe_public_topic(THOST_TE_RESUME_TYPE::THOST_TERT_QUICK);
    api.init();
    let driver = Gateway { api, cfg: &c };
    state::drive(
        &driver,
        &rx,
        quit,
        out,
        commands,
        c.timeout,
        Duration::from_millis(1100),
    )
}
