"""Build a network-free mock TraderApi against the same 6.7.13 C++ header as ctp2rs.

Trading scenarios run only in this network-free fixture. The generated subclass
lets the compiler check vendor calling signatures, including virtual dispatch.
"""
import json
import os
import platform
import re
import subprocess
import sys
from pathlib import Path

BODIES = {
    "RegisterSpi": "spi = pSpi;",
    "Init": "spi->OnFrontConnected();",
    "Release": "delete this;",
    "ReqAuthenticate": """
        if (strcmp(pReqAuthenticateField->UserID, "offline")) abort();
        if (memcmp(pReqAuthenticateField->UserProductInfo, "0123456789", 11)) abort();
        CThostFtdcRspAuthenticateField a{};
        spi->OnRspAuthenticate(&a,nullptr,nRequestID,true); return 0;""",
    "ReqUserLogin": """
        if (memcmp(pReqUserLoginField->UserProductInfo, "0123456789", 11)) abort();
        CThostFtdcRspUserLoginField a{}; strcpy(a.TradingDay,"20261211"); a.FrontID=1; a.SessionID=2; strcpy(a.MaxOrderRef,"17");
        logged_in=true;spi->OnRspUserLogin(&a,nullptr,nRequestID,true); return 0;""",
    "ReqSettlementInfoConfirm": """
        if (!logged_in || settlement_confirmed) return -95;
        settlement_confirmed=true;spi->OnRspSettlementInfoConfirm(pSettlementInfoConfirm,nullptr,nRequestID,true); return 0;""",
    "ReqQryInstrumentCommissionRate": r"""
        auto q=pQryInstrumentCommissionRate;
        if (strcmp(q->BrokerID,"9999") || strcmp(q->InvestorID,"offline") || strcmp(q->ExchangeID,"DCE")) return -91;
        if (strcmp(q->InstrumentID,"m2705")) {spi->OnRspQryInstrumentCommissionRate(nullptr,nullptr,nRequestID,true);return 0;}
        if (!commission_retried){commission_retried=true;return -3;}
        CThostFtdcInstrumentCommissionRateField a{};
        strcpy(a.ExchangeID,"DCE");strcpy(a.BrokerID,"9999");strcpy(a.InvestUnitID,"unit-A");
        a.InvestorRange='3';a.BizType='1';strcpy(a.InstrumentID,"m");
        a.OpenRatioByMoney=0.000123; a.OpenRatioByVolume=1.1;
        a.CloseRatioByMoney=0.000234; a.CloseRatioByVolume=2.2;
        a.CloseTodayRatioByMoney=0.000345; a.CloseTodayRatioByVolume=3.3;
        strcpy(a.InvestorID,"other");spi->OnRspQryInstrumentCommissionRate(&a,nullptr,nRequestID,false);
        strcpy(a.InvestorID,"offline");spi->OnRspQryInstrumentCommissionRate(&a,nullptr,nRequestID,false);
        strcpy(a.InstrumentID,"m2705");strcpy(a.InvestUnitID,"unit-B");a.CloseTodayRatioByMoney=0.0;
        spi->OnRspQryInstrumentCommissionRate(&a,nullptr,nRequestID,true);return 0;""",
    "ReqQryInstrumentOrderCommRate": r"""
        auto q=pQryInstrumentOrderCommRate;
        if (!order_fee_retried){order_fee_retried=true;return -2;}
        if (strcmp(q->BrokerID,"9999") || strcmp(q->InvestorID,"offline")) return -91;
        CThostFtdcInstrumentOrderCommRateField a{};strcpy(a.ExchangeID,"CFFEX");strcpy(a.InstrumentID,"IF");
        a.InvestorRange='1'; a.HedgeFlag='1'; a.OrderCommByVolume=0.0;a.OrderActionCommByVolume=0.2;
        a.OrderCommByTrade=0.3; a.OrderActionCommByTrade=0.4;
        spi->OnRspQryInstrumentOrderCommRate(&a,nullptr,nRequestID-1,false);
        spi->OnRspQryInstrumentOrderCommRate(&a,nullptr,nRequestID,false);
        a.HedgeFlag='3';a.OrderCommByVolume=0.5;spi->OnRspQryInstrumentOrderCommRate(&a,nullptr,nRequestID,false);
        CThostFtdcRspInfoField e{};e.ErrorID=86;
        spi->OnRspQryInstrumentOrderCommRate(nullptr,strcmp(q->InstrumentID,"IF2703")?&e:nullptr,nRequestID,true);
        return 0;""",
    "ReqQryInvestorPositionDetail": r"""
        auto q=pQryInvestorPositionDetail;
        if (strcmp(q->BrokerID,"9999") || strcmp(q->InvestorID,"offline")) return -91;
        bool all=!q->InstrumentID[0] && !q->ExchangeID[0];
        if (!all && (strcmp(q->InstrumentID,"m2705") || strcmp(q->ExchangeID,"DCE"))) {
            spi->OnRspQryInvestorPositionDetail(nullptr,nullptr,nRequestID,true);return 0;
        }
        CThostFtdcInvestorPositionDetailField a{};strcpy(a.BrokerID,"9999");strcpy(a.InvestorID,"other");
        strcpy(a.ExchangeID,"DCE");strcpy(a.InstrumentID,"m2705");strcpy(a.OpenDate,"20261210");
        strcpy(a.TradingDay,"20261211");strcpy(a.TradeID,"shared");strcpy(a.InvestUnitID,"unit-A");a.Direction='0';a.HedgeFlag='1';
        a.Volume=2;a.OpenPrice=3000.5;a.TradeType='0';a.Margin=82;a.ExchMargin=72;
        a.CloseVolume=1;a.CloseAmount=30500;a.PositionProfitByDate=-5.0;a.PositionProfitByTrade=12.5;
        spi->OnRspQryInvestorPositionDetail(&a,nullptr,nRequestID,false);
        strcpy(a.InvestorID,"offline");spi->OnRspQryInvestorPositionDetail(&a,nullptr,nRequestID,false);
        strcpy(a.OpenDate,"20261211");strcpy(a.InvestUnitID,"unit-B");a.Direction='1';a.Volume=1;
        spi->OnRspQryInvestorPositionDetail(&a,nullptr,nRequestID,false);
        strcpy(a.ExchangeID,"SHFE");strcpy(a.InstrumentID,"rb2705");a.SettlementPrice=std::numeric_limits<double>::max();
        spi->OnRspQryInvestorPositionDetail(&a,nullptr,nRequestID,false);
        spi->OnRspQryInvestorPositionDetail(nullptr,nullptr,nRequestID,true);return 0;""",
    "ReqQryInstrumentMarginRate": r"""
        auto q=pQryInstrumentMarginRate;
        if (strcmp(q->BrokerID,"9999") || strcmp(q->InvestorID,"offline") || q->HedgeFlag!='1') return -91;
        CThostFtdcRspInfoField e{}; e.ErrorID=84;
        if (!strcmp(q->InstrumentID,"IF2703")){spi->OnRspError(&e,nRequestID,true); return 0;}
        if (strcmp(q->ExchangeID,"DCE")) return -92;
        if (!rate_retried){rate_retried=true;return -3;}
        spi->OnRspQryInstrumentMarginRate(nullptr,&e,nRequestID-1,true);
        CThostFtdcInstrumentMarginRateField a{};
        strcpy(a.ExchangeID,"DCE");strcpy(a.BrokerID,"9999");strcpy(a.InvestorID,"offline");
        a.HedgeFlag='1';a.InvestorRange='3';a.LongMarginRatioByMoney=0.12345;a.ShortMarginRatioByMoney=0.15678;
        a.LongMarginRatioByVolume=1.5;a.ShortMarginRatioByVolume=2.5;
        if (!strcmp(q->InstrumentID,"m2705")){
            strcpy(a.InstrumentID,"m");spi->OnRspQryInstrumentMarginRate(&a,nullptr,nRequestID,false);
            strcpy(a.InstrumentID,"m2705");a.LongMarginRatioByMoney=0.10125;
            spi->OnRspQryInstrumentMarginRate(&a,nullptr,nRequestID,false);
        }else if (!strcmp(q->InstrumentID,"a2705")){
            strcpy(a.InstrumentID,"a");a.IsRelative=1;
            spi->OnRspQryInstrumentMarginRate(&a,nullptr,nRequestID,false);
        }
        spi->OnRspQryInstrumentMarginRate(nullptr,nullptr,nRequestID,true);return 0;""",
    "ReqQrySettlementInfo": r"""
        if (strcmp(pQrySettlementInfo->InvestorID,"offline") || strcmp(pQrySettlementInfo->BrokerID,"9999")) return -91;
        CThostFtdcRspInfoField e{}; e.ErrorID=83;
        if (!strcmp(pQrySettlementInfo->TradingDay,"20261209")) {
            if (!statement_error_sent) {statement_error_sent=true;spi->OnRspError(&e,nRequestID,true);}
            else spi->OnRspQrySettlementInfo(nullptr,nullptr,nRequestID,true);
            return 0;
        }
        if (strcmp(pQrySettlementInfo->TradingDay,"20261210") || statement_done) return -92;
        statement_done=true;
        spi->OnRspQrySettlementInfo(nullptr,&e,nRequestID-1,true);
        CThostFtdcSettlementInfoField a{}; strcpy(a.TradingDay,"20261210");
        // Split GBK "中" across fragments; deliver them out of sequence.
        a.SequenceNo=2; strcpy(a.Content,"\xd0  \r\n");
        spi->OnRspQrySettlementInfo(&a,nullptr,nRequestID,false);
        a.SequenceNo=1; strcpy(a.Content,"  \xd6");
        spi->OnRspQrySettlementInfo(&a,nullptr,nRequestID,false);
        spi->OnRspQrySettlementInfo(nullptr,nullptr,nRequestID,true);return 0;""",
    "ReqQryBrokerTradingParams": """
        auto q=pQryBrokerTradingParams;
        if (strcmp(q->BrokerID,"9999") || strcmp(q->InvestorID,"offline") || strcmp(q->CurrencyID,"CNY")) return -96;
        CThostFtdcBrokerTradingParamsField p{};
        strcpy(p.CurrencyID,"CNY");p.Algorithm='1';p.AvailIncludeCloseProfit='0';
        spi->OnRspQryBrokerTradingParams(&p,nullptr,nRequestID,true);return 0;""",
    "ReqQryInvestorPosition": """
        // The same unfiltered account request is used at startup and after
        // a fill, including fills on just one instrument.
        if (strcmp(pQryInvestorPosition->BrokerID,"9999") ||
            strcmp(pQryInvestorPosition->InvestorID,"offline") ||
            pQryInvestorPosition->InstrumentID[0] || pQryInvestorPosition->ExchangeID[0] ||
            pQryInvestorPosition->InvestUnitID[0]) abort();
        CThostFtdcInvestorPositionField p{}; strcpy(p.ExchangeID,"DCE"); strcpy(p.InstrumentID,"m2705");
        if (roundtrip==1) {
            spi->OnRspQryInvestorPosition(nullptr,nullptr,nRequestID,true);return 0;
        }
        p.PosiDirection='2'; p.HedgeFlag='1'; p.PositionDate='1'; p.Position=3; p.TodayPosition=1; p.OpenVolume=1;
        p.YdPosition=2;p.OpenCost=2800;p.PositionCost=2900;p.PreSettlementPrice=95;
        p.UseMargin=18;p.PositionProfit=100;p.ShortFrozen=1;
        if (filled) {p.Position+=3;p.TodayPosition+=3;p.OpenVolume+=3;p.OpenCost+=3000;p.PositionCost+=3000;p.UseMargin+=18;}
        if (roundtrip==2) {
            p.Position=1;p.OpenVolume=2;p.CloseVolume=3;p.OpenCost=p.PositionCost=1010;
            p.UseMargin=6;p.ShortFrozen=0;p.PositionProfit=0;p.CloseProfit=130;
        }
        spi->OnRspQryInvestorPosition(&p,nullptr,nRequestID,false);
        if (placed && !filled) {
            // The old position row is already delivered. Fill three, send a duplicate,
            // then an outdated order report. End this same query only afterwards.
            CThostFtdcTradeField t{}; strcpy(t.TradingDay,"20261211"); strcpy(t.ExchangeID,"DCE");
            strcpy(t.InstrumentID,"m2705"); strcpy(t.TradeID,"partial"); strcpy(t.OrderSysID,"SYSNEW");
            t.OffsetFlag='0';t.Direction='0';t.HedgeFlag='1';t.Volume=3;t.Price=100;
            partial=t;
            spi->OnRtnTrade(&t); spi->OnRtnTrade(&t); spi->OnRtnOrder(&mine);
            filled=true; mine.VolumeTraded=3; mine.VolumeTotal=7;mine.OrderStatus='1';
        }
        spi->OnRspQryInvestorPosition(nullptr,nullptr,nRequestID,true); return 0;""",
    "ReqQryTradingAccount": """
        CThostFtdcTradingAccountField a{}; strcpy(a.CurrencyID,"CNY"); a.Balance=101; a.Available=81;
        a.PositionProfit=100;a.PreBalance=1;a.CurrMargin=18;a.FrozenMargin=2;
        if (filled) {a.CurrMargin+=18;a.Available-=18;}
        if (roundtrip) {
            a.PositionProfit=0;a.CloseProfit=130;a.Balance=131;
            a.CurrMargin=roundtrip==2 ? 6 : 0;a.Available=129-a.CurrMargin;
        }
        spi->OnRspQryTradingAccount(&a,nullptr,nRequestID,true); return 0;""",
    "ReqQryOrder": """
        CThostFtdcOrderField o{}; strcpy(o.ExchangeID,"DCE"); strcpy(o.InstrumentID,"m2705");
        strcpy(o.OrderSysID,"OS");strcpy(o.OrderRef,"17");o.VolumeTotalOriginal=3;o.VolumeTraded=1;
        o.VolumeTotal=2;o.FrontID=1;o.SessionID=2;o.Direction='0';o.CombOffsetFlag[0]='0';
        o.OrderStatus='1';spi->OnRspQryOrder(&o,nullptr,nRequestID,false);
        if(placed) spi->OnRspQryOrder(&mine,nullptr,nRequestID,false);
        spi->OnRspQryOrder(nullptr,nullptr,nRequestID,true);return 0;""",
    "ReqOrderInsert": """
        auto q=pInputOrder;
        if (q->ContingentCondition != THOST_FTDC_CC_Immediately ||
            q->ForceCloseReason != THOST_FTDC_FCC_NotForceClose) return -99;
        if (!strcmp(q->InstrumentID,"a2705") && q->OrderPriceType == THOST_FTDC_OPT_LimitPrice) {
            bool fok = q->VolumeCondition == THOST_FTDC_VC_CV;
            if (q->TimeCondition != THOST_FTDC_TC_IOC || q->VolumeTotalOriginal != 2 ||
                (!fok && q->VolumeCondition != THOST_FTDC_VC_AV) ||
                q->MinVolume != (fok ? 2 : 1)) return -99;
            CThostFtdcOrderField o{};
            o.FrontID=1; o.SessionID=2; strcpy(o.OrderRef,q->OrderRef);
            strcpy(o.ExchangeID,q->ExchangeID); strcpy(o.InstrumentID,q->InstrumentID);
            strcpy(o.OrderSysID,q->OrderRef); o.Direction=q->Direction;
            o.CombOffsetFlag[0]=q->CombOffsetFlag[0]; o.CombHedgeFlag[0]=q->CombHedgeFlag[0];
            o.OrderPriceType=q->OrderPriceType; o.LimitPrice=q->LimitPrice;
            o.TimeCondition=q->TimeCondition; o.VolumeCondition=q->VolumeCondition;
            o.VolumeTotalOriginal=2; o.VolumeTraded=fok ? 0 : 1; o.VolumeTotal=2-o.VolumeTraded;
            o.OrderSubmitStatus=q->LimitPrice==103 ? THOST_FTDC_OSS_InsertRejected : THOST_FTDC_OSS_Accepted;
            o.OrderStatus=THOST_FTDC_OST_Canceled;
            spi->OnRtnOrder(&o);  // No prior queueing report.
            if (!fok) {
                CThostFtdcTradeField t{};
                strcpy(t.InstrumentID,q->InstrumentID); strcpy(t.ExchangeID,q->ExchangeID);
                strcpy(t.TradeID,q->OrderRef); strcpy(t.OrderSysID,o.OrderSysID);
                t.Direction=q->Direction; t.OffsetFlag=o.CombOffsetFlag[0]; t.HedgeFlag=o.CombHedgeFlag[0];
                t.Volume=1; t.Price=q->LimitPrice;
                spi->OnRtnTrade(&t);
            }
            return 0;
        }
        if (!strcmp(q->InstrumentID,"m2705") && q->LimitPrice==101 && roundtrip<2) {
            if (q->VolumeTotalOriginal!=(roundtrip?1:3) || q->CombOffsetFlag[0]!=(roundtrip?'0':'1')
                || q->Direction!=(roundtrip?'0':'1')) return -99;
            CThostFtdcOrderField o{};o.FrontID=1;o.SessionID=2;strcpy(o.OrderRef,q->OrderRef);
            strcpy(o.ExchangeID,"DCE");strcpy(o.InstrumentID,"m2705");strcpy(o.OrderSysID,q->OrderRef);
            o.VolumeTotalOriginal=o.VolumeTraded=q->VolumeTotalOriginal;o.OrderStatus='0';
            o.CombOffsetFlag[0]=q->CombOffsetFlag[0];o.Direction=q->Direction;
            o.OrderPriceType='2';o.LimitPrice=q->LimitPrice;
            auto& t=executions[roundtrip++];
            strcpy(t.ExchangeID,"DCE");strcpy(t.InstrumentID,"m2705");
            strcpy(t.TradeID,q->OrderRef);strcpy(t.OrderSysID,q->OrderRef);
            t.OffsetFlag=o.CombOffsetFlag[0];t.Direction=o.Direction;t.HedgeFlag='1';
            t.Volume=o.VolumeTraded;t.Price=q->LimitPrice;
            spi->OnRtnOrder(&o);spi->OnRtnTrade(&t);return 0;
        }
        if (strcmp(q->InstrumentID,"m2705")) {
            bool ok=false;
            if (!strcmp(q->InstrumentID,"SP au2610&au2704"))
                ok=q->OrderPriceType=='2' && q->LimitPrice==-2 && q->CombOffsetFlag[1]=='3' && q->CombHedgeFlag[1]=='1' && !q->IsSwapOrder;
            if (!strcmp(q->InstrumentID,"SP m2701&m2705"))
                ok=q->OrderPriceType=='2' && q->LimitPrice==0 && q->IsSwapOrder==1 && !q->CombOffsetFlag[1];
            if (!strcmp(q->InstrumentID,"a2705"))
                ok=q->OrderPriceType=='1' && q->LimitPrice==0 && q->TimeCondition=='1';
            if (!strcmp(q->InstrumentID,"IF2703"))
                ok=(q->OrderPriceType=='3'||q->OrderPriceType=='G') && q->LimitPrice==0 && q->TimeCondition=='1';
            if (!ok) return -99;
            CThostFtdcOrderField o{}; o.FrontID=1; o.SessionID=2; strcpy(o.ExchangeID,q->ExchangeID);
            strcpy(o.InstrumentID,q->InstrumentID); strcpy(o.OrderRef,q->OrderRef); strcpy(o.OrderSysID,q->OrderRef);
            o.VolumeTotalOriginal=o.VolumeTotal=q->VolumeTotalOriginal; o.OrderStatus='5'; o.Direction=q->Direction;
            memcpy(o.CombOffsetFlag,q->CombOffsetFlag,sizeof(o.CombOffsetFlag));
            o.IsSwapOrder=q->IsSwapOrder; o.OrderPriceType=q->OrderPriceType; o.LimitPrice=q->LimitPrice;
            o.TimeCondition=q->TimeCondition; o.VolumeCondition=q->VolumeCondition; strcpy(o.StatusMsg,"wire ok");
            spi->OnRtnOrder(&o);return 0;
        }
        if (strcmp(q->BrokerID,"9999")||strcmp(q->InvestorID,"offline")||!q->OrderRef[0]
            ||strcmp(q->InstrumentID,"m2705")||q->VolumeTotalOriginal!=10||q->LimitPrice!=100
            ||q->CombOffsetFlag[0]!='0'||q->CombHedgeFlag[0]!='1'||q->Direction!='0'
            ||q->OrderPriceType!='2'||q->TimeCondition!='3'||q->VolumeCondition!='1') abort();
        if (placed) {CThostFtdcRspInfoField e{};e.ErrorID=77;spi->OnRspOrderInsert(q,&e,nRequestID,true);return 0;}
        placed=true; mine.FrontID=1;mine.SessionID=2;strcpy(mine.OrderRef,q->OrderRef);
        strcpy(mine.OrderSysID,"SYSNEW");strcpy(mine.ExchangeID,"DCE");strcpy(mine.InstrumentID,"m2705");
        mine.VolumeTotalOriginal=10;mine.VolumeTotal=10;mine.Direction='0';mine.CombOffsetFlag[0]='0';
        mine.OrderPriceType='2';mine.TimeCondition='3';mine.VolumeCondition='1';mine.LimitPrice=100;
        strcpy(mine.StatusMsg, "\\xd2\\xd1\\xb1\\xa8\\xb5\\xa5");  // GBK: 已报单
        mine.OrderStatus='3';spi->OnRtnOrder(&mine);return 0;""",
    "ReqOrderAction": """
        auto a=pInputOrderAction;
        if (!filled || a->FrontID!=1 || a->SessionID!=2 || strcmp(a->OrderRef,mine.OrderRef)
            || a->ActionFlag!='0'||strcmp(a->InstrumentID,"m2705")) abort();
        if(!cancel_attempted){cancel_attempted=true;CThostFtdcRspInfoField e{};e.ErrorID=78;
            spi->OnRspOrderAction(a,&e,nRequestID,true);return 0;}
        mine.OrderStatus='5';spi->OnRtnOrder(&mine);return 0;""",
    "ReqQryTrade": """
        CThostFtdcTradeField t{};strcpy(t.ExchangeID,"DCE");strcpy(t.InstrumentID,"m2705");
        strcpy(t.OrderSysID,"OS");strcpy(t.TradeID,"T1");t.Direction='0';t.OffsetFlag='0';t.HedgeFlag='1';t.Volume=1;t.Price=100;
        spi->OnRspQryTrade(&t,nullptr,nRequestID,false);
        if(filled) spi->OnRspQryTrade(&partial,nullptr,nRequestID,false);
        for (int i=0;i<roundtrip;i++) spi->OnRspQryTrade(&executions[i],nullptr,nRequestID,false);
        spi->OnRspQryTrade(nullptr,nullptr,nRequestID,true);return 0;"""
}

def build(out, *, forbid_trade_requests=False, expected_fronts=("tcp://offline:1",)):
    project = Path(__file__).resolve().parents[1]
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--locked"], cwd=project
    ))
    manifest = next(p["manifest_path"] for p in metadata["packages"] if p["name"] == "ctp2rs")
    sdk = Path(manifest).parent / "api/ctp/v6.7.13"
    mac = sys.platform == "darwin"
    header = next(p for p in sdk.rglob("ThostFtdcTraderApi.h")
                  if ("MacOS" if mac else "linux64") in str(p) and ".framework" not in str(p))
    text = header.read_text(errors="replace").split("class TRADER_API_EXPORT CThostFtdcTraderApi")[-1]
    decls = re.findall(r"^\s*virtual\s+([^;]+?)\s*=\s*0\s*;",text,re.M)
    methods = []
    for decl in decls:
        name = re.search(r"(\w+)\s*\(", decl)[1]
        body = BODIES.get(name)
        if name == "RegisterFront":
            addresses = ", ".join(json.dumps(value) for value in expected_fronts)
            body = (f"const char* expected[] = {{{addresses}}}; "
                    f"if (registered_fronts >= {len(expected_fronts)} || "
                    "strcmp(pszFrontAddress, expected[registered_fronts++])) abort();")
        elif name == "Init":
            body = f"if (registered_fronts != {len(expected_fronts)}) abort(); " + body
        if body is None:
            if name.startswith("Subscribe"): body = ""
            elif name == "GetTradingDay": body = 'return "20261211";'
            else: body = 'abort();'
        if forbid_trade_requests and name in {"ReqOrderInsert", "ReqOrderAction"}:
            # Fail the offline query test if it ever reaches either trading entry point.
            body = "abort();"
        if name.startswith("ReqQry") and name in BODIES:
            # Refuse concurrent/too-early vendor calls locally, just like the
            # SDK. A second accepted history scan is a test failure.
            if name in ("ReqQryOrder", "ReqQryTrade"):
                guard = "queried_orders" if name == "ReqQryOrder" else "queried_trades"
                body = f"if ({guard}) abort(); {guard}=true;\n" + body
            body = "if (!settlement_confirmed) return -98; if (int rc=admit_query()) return rc;\n" + body
        methods.append(decl+" override {"+body+"}")
    source = out/"trader.cpp"
    source.write_text('#include "ThostFtdcTraderApi.h"\n#include <cstdlib>\n#include <cstring>\n#include <limits>\n#include <chrono>\n'
                      +'#include <string>\nstatic std::string flow;\nextern "C" const char *td_flow_path() { return flow.c_str(); }\n'
                      +'class Fixture final:public CThostFtdcTraderApi {public:CThostFtdcTraderSpi* spi=nullptr; int registered_fronts=0; bool logged_in=false,settlement_confirmed=false,order_fee_retried=false,commission_retried=false,rate_retried=false,placed=false,filled=false,cancel_attempted=false,statement_error_sent=false,statement_done=false; CThostFtdcOrderField mine{};\n'
                      +"""int roundtrip=0; CThostFtdcTradeField executions[2]{},partial{};
                          bool queried_orders=false, queried_trades=false;
                          std::chrono::steady_clock::time_point previous_query{}, previous_attempt{};
                          int admit_query() {
                              using namespace std::chrono;
                              auto now=steady_clock::now();
                              if (now-previous_attempt < milliseconds(9)) return -98;
                              previous_attempt=now;
                              // Keep time to observe a quote between the fill and its next result.
                              if (now-previous_query < milliseconds(placed || roundtrip ? 750 : 60)) return -3;
                              previous_query=now;
                              return 0;
                          }
                      """
                      +'\n'.join(methods)+'\n};\n'
                      +'CThostFtdcTraderApi* CThostFtdcTraderApi::CreateFtdcTraderApi(const char *path,bool){flow=path; return new Fixture();}\n')
    library=out/("fixture.dylib" if mac else "fixture.so")
    cmd=[os.getenv("CXX","c++"),"-std=c++17","-I",str(header.parent),str(source),"-o",str(library)]
    cmd += ["-dynamiclib","-arch",platform.machine()] if mac else ["-shared","-fPIC"]
    subprocess.run(cmd,check=True)
    return library



def build_md(out):
    """Compile a real MdApi ABI fixture with controllable depth and connection callbacks."""
    import ctypes
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--locked"], cwd=Path(__file__).resolve().parents[1]
    ))
    manifest = next(p["manifest_path"] for p in metadata["packages"] if p["name"] == "ctp2rs")
    sdk = Path(manifest).parent / "api/ctp/v6.7.13"
    mac = sys.platform == "darwin"
    header = next(p for p in sdk.rglob("ThostFtdcMdApi.h")
                  if ("MacOS" if mac else "linux64") in str(p) and ".framework" not in str(p))
    library = out / ("fixture_md.dylib" if mac else "fixture_md.so")
    cmd = [os.getenv("CXX", "c++"), "-std=c++17", "-I", str(header.parent),
           str(Path(__file__).with_name("fixture_md.cpp")), "-o", str(library)]
    cmd += ["-dynamiclib", "-arch", platform.machine()] if mac else ["-shared", "-fPIC"]
    subprocess.run(cmd, check=True)
    lib = ctypes.CDLL(str(library))
    lib.md_tick.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int, ctypes.c_double, ctypes.c_char_p]
    lib.md_tick.restype = lib.md_disconnect.restype = None
    lib.md_count.argtypes = [ctypes.c_int]
    return lib
