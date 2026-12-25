//! Validate a TqSdk future/option/spread order and construct the CTP 6.7.13 wire fields.
use super::book::s;
use crate::common::Config;
use ctp2rs::{ffi::SetString, v1alpha1::*};
use serde_json::Value;

pub(super) fn offset(value: &str) -> Option<TThostFtdcOffsetFlagType> {
    match value {
        "OPEN" => Some(THOST_FTDC_OF_Open),
        "CLOSE" => Some(THOST_FTDC_OF_Close),
        "CLOSETODAY" => Some(THOST_FTDC_OF_CloseToday),
        _ => None,
    }
}

pub fn legs(instrument: &str) -> Option<(&str, &str)> {
    let (_, pair) = instrument.split_once(' ')?;
    let (a, b) = pair.split_once('&')?;
    (!a.is_empty() && !b.is_empty() && !b.contains('&')).then_some((a, b))
}

fn future_leg(leg: &str) -> bool {
    let i = leg.bytes().take_while(u8::is_ascii_alphabetic).count();
    i > 0 && matches!(leg.len() - i, 3 | 4) && leg[i..].bytes().all(|b| b.is_ascii_digit())
}

pub fn input(
    p: &Value,
    cfg: &Config,
    reference: &str,
    id: i32,
) -> Result<CThostFtdcInputOrderField, String> {
    let mut q = CThostFtdcInputOrderField::default();
    let ex = s(p, "exchange_id");
    let ins = s(p, "instrument_id");
    if !matches!(ex, "SHFE" | "INE" | "CZCE" | "DCE" | "GFEX" | "CFFEX")
        || ins.is_empty()
        || !ins.is_ascii()
        || ins.as_bytes().contains(&0)
        || ins.len() >= q.InstrumentID.len()
    {
        return Err("invalid CTP exchange or instrument".into());
    }
    let class = s(p, "instrument_class");
    let combo = matches!(class, "COMBINE" | "FUTURE_COMBINE");
    if !(combo || matches!(class, "FUTURE" | "OPTION" | "FUTURE_OPTION"))
        || combo != ins.contains('&')
        || (combo && legs(ins).is_none())
    {
        return Err("unsupported instrument class or spread identifier".into());
    }
    q.Direction = match s(p, "direction") {
        "BUY" => THOST_FTDC_D_Buy,
        "SELL" => THOST_FTDC_D_Sell,
        _ => return Err("invalid direction".into()),
    };
    q.CombOffsetFlag[0] = offset(s(p, "offset")).ok_or("invalid offset")?;
    q.CombHedgeFlag[0] = THOST_FTDC_HF_Speculation;
    if let Some(v) = p.get("offset_leg2") {
        if !combo || !matches!(ex, "SHFE" | "INE") {
            return Err("second-leg offset requires an SHFE/INE spread".into());
        }
        q.CombOffsetFlag[1] = offset(v.as_str().unwrap_or("")).ok_or("invalid offset")?;
        q.CombHedgeFlag[1] = THOST_FTDC_HF_Speculation;
    }
    if let Some(v) = p.get("is_swap_order") {
        let swap = v.as_bool().ok_or("is_swap_order must be boolean")?;
        if swap
            && !(combo
                && matches!(ex, "CZCE" | "DCE")
                && legs(ins).is_some_and(|(a, b)| future_leg(a) && future_leg(b)))
        {
            return Err("swap requires a CZCE/DCE futures spread".into());
        }
        q.IsSwapOrder = i32::from(swap);
    }
    let price_type = s(p, "price_type");
    if price_type != "LIMIT" && !p["limit_price"].is_null() {
        return Err("non-limit orders cannot specify a limit price".into());
    }
    q.OrderPriceType = match price_type {
        "LIMIT" => {
            q.LimitPrice = p["limit_price"]
                .as_f64()
                .filter(|x| x.is_finite() && (combo || *x > 0.0))
                .ok_or("invalid limit price")?;
            THOST_FTDC_OPT_LimitPrice
        }
        "ANY"
            if matches!(ex, "CZCE" | "DCE" | "GFEX")
                && !(ex == "DCE" && matches!(class, "OPTION" | "FUTURE_OPTION")) =>
        {
            THOST_FTDC_OPT_AnyPrice
        }
        "BEST" if ex == "CFFEX" => THOST_FTDC_OPT_BestPrice,
        "FIVELEVEL" if ex == "CFFEX" => THOST_FTDC_OPT_FiveLevelPrice,
        _ => return Err("unsupported price type for this instrument".into()),
    };
    let tc = s(p, "time_condition");
    let vc = s(p, "volume_condition");
    if (price_type != "LIMIT" && tc != "IOC")
        || (vc == "ALL"
            && (matches!(price_type, "BEST" | "FIVELEVEL") || (ex == "CZCE" && class == "FUTURE")))
    {
        return Err("unsupported order conditions".into());
    }
    (q.TimeCondition, q.VolumeCondition) = match (tc, vc) {
        ("GFD", "ANY") => (THOST_FTDC_TC_GFD, THOST_FTDC_VC_AV),
        ("IOC", "ANY") => (THOST_FTDC_TC_IOC, THOST_FTDC_VC_AV),
        ("IOC", "ALL") => (THOST_FTDC_TC_IOC, THOST_FTDC_VC_CV),
        _ => return Err("unsupported order conditions".into()),
    };
    q.VolumeTotalOriginal = p["volume"]
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or("invalid quantity")?;
    q.MinVolume = if vc == "ALL" {
        q.VolumeTotalOriginal
    } else {
        1
    };
    q.BrokerID.set_str(&cfg.broker);
    q.InvestorID.set_str(&cfg.user);
    q.UserID.set_str(&cfg.user);
    q.ExchangeID.set_str(ex);
    q.InstrumentID.set_str(ins);
    q.OrderRef.set_str(reference);
    q.RequestID = id;
    q.ContingentCondition = THOST_FTDC_CC_Immediately;
    q.ForceCloseReason = THOST_FTDC_FCC_NotForceClose;
    Ok(q)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode(
        exchange: &str,
        instrument: &str,
        class: &str,
        price: &str,
        extra: Value,
    ) -> Result<CThostFtdcInputOrderField, String> {
        let cfg = Config {
            fronts: Vec::new(),
            broker: "9999".into(),
            user: "u".into(),
            app: String::new(),
            code: String::new(),
            password: String::new(),
            user_product_info: Default::default(),
            library: Default::default(),
            flow_path: None,
            production: true,
            timeout: std::time::Duration::ZERO,
        };
        let mut order = json!({"exchange_id":exchange,"instrument_id":instrument,"instrument_class":class,
            "price_type":price,"time_condition":"IOC","volume_condition":"ANY","direction":"BUY","offset":"OPEN","volume":2});
        order
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        input(&order, &cfg, "12", 10)
    }

    #[test]
    fn spread_and_market_wire_fields() {
        for (ex, ins) in [("SHFE", "SPC cu2609&al2609"), ("INE", "SP sc2609&sc2610")] {
            let q = encode(
                ex,
                ins,
                "FUTURE_COMBINE",
                "LIMIT",
                json!({"limit_price":-1,"offset_leg2":"CLOSETODAY"}),
            )
            .unwrap();
            assert_eq!(
                (
                    q.CombOffsetFlag[..2].to_vec(),
                    q.CombHedgeFlag[..2].to_vec()
                ),
                (vec![48, 51], vec![49, 49])
            );
            assert_eq!((q.IsSwapOrder, q.LimitPrice), (0, -1.0));
        }
        for (ex, ins) in [("CZCE", "SPD SR609&SR701"), ("DCE", "SP m2701&m2705")] {
            let q = encode(
                ex,
                ins,
                "COMBINE",
                "LIMIT",
                json!({"limit_price":0,"is_swap_order":true}),
            )
            .unwrap();
            assert_eq!((q.IsSwapOrder, q.CombOffsetFlag[1]), (1, 0));
        }
        for (ex, price, flag) in [
            ("CZCE", "ANY", b'1'),
            ("CFFEX", "BEST", b'3'),
            ("CFFEX", "FIVELEVEL", b'G'),
        ] {
            let q = encode(ex, "X", "FUTURE", price, json!({})).unwrap();
            assert_eq!(
                (q.OrderPriceType as u8, q.LimitPrice, q.TimeCondition as u8),
                (flag, 0.0, b'1')
            );
        }
    }

    #[test]
    fn incompatible_orders_are_not_sent() {
        for (ex, ins, class, price, extra) in [
            ("SHFE", "cu2609", "FUTURE", "ANY", json!({})),
            ("DCE", "m2705", "FUTURE", "BEST", json!({})),
            ("DCE", "m2705-C-3000", "OPTION", "ANY", json!({})),
            (
                "CFFEX",
                "IF2701",
                "FUTURE",
                "FIVELEVEL",
                json!({"volume_condition":"ALL"}),
            ),
            (
                "DCE",
                "m2705",
                "FUTURE",
                "LIMIT",
                json!({"is_swap_order":true,"limit_price":10}),
            ),
            (
                "DCE",
                "SP m2701&m2705",
                "COMBINE",
                "LIMIT",
                json!({"offset_leg2":"OPEN","limit_price":10}),
            ),
            (
                "SHFE",
                "SP cu2609&cu2610",
                "COMBINE",
                "LIMIT",
                json!({"is_swap_order":true,"limit_price":10}),
            ),
        ] {
            assert!(encode(ex, ins, class, price, extra).is_err());
        }
    }
}
