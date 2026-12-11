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
    "RegisterFront": "if (strcmp(pszFrontAddress, \"tcp://offline:1\")) abort();",
    "Init": "spi->OnFrontConnected();",
    "Release": "delete this;",
    "ReqAuthenticate": """
        if (strcmp(pReqAuthenticateField->UserID, "offline")) abort();
        CThostFtdcRspAuthenticateField a{};
        spi->OnRspAuthenticate(&a,nullptr,nRequestID,true); return 0;""",
    "ReqUserLogin": """
        CThostFtdcRspUserLoginField a{}; strcpy(a.TradingDay,"20261211"); a.FrontID=1; a.SessionID=2; strcpy(a.MaxOrderRef,"17");
        spi->OnRspUserLogin(&a,nullptr,nRequestID,true); return 0;""",
    "ReqSettlementInfoConfirm": """
        spi->OnRspSettlementInfoConfirm(pSettlementInfoConfirm,nullptr,nRequestID,true); return 0;""",
    "ReqQryInvestorPosition": """
        if (pQryInvestorPosition->InstrumentID[0] || !pQryInvestorPosition->InvestorID[0]) abort();
        CThostFtdcInvestorPositionField p{}; strcpy(p.ExchangeID,"DCE"); strcpy(p.InstrumentID,"m2705");
        p.PosiDirection='2'; p.HedgeFlag='1'; p.PositionDate='1'; p.Position=3; p.TodayPosition=1; p.OpenVolume=1;
        if (filled) {p.Position+=3;p.TodayPosition+=3;p.OpenVolume+=3;}
        spi->OnRspQryInvestorPosition(&p,nullptr,nRequestID,false);
        if (placed && !filled) {
            // The old position row is already delivered. Fill three, send a duplicate,
            // then an outdated order report. End this same query only afterwards.
            CThostFtdcTradeField t{}; strcpy(t.TradingDay,"20261211"); strcpy(t.ExchangeID,"DCE");
            strcpy(t.InstrumentID,"m2705"); strcpy(t.TradeID,"partial"); strcpy(t.OrderSysID,"SYSNEW");
            t.OffsetFlag='0';t.Direction='0';t.HedgeFlag='1';t.Volume=3;t.Price=100;
            spi->OnRtnTrade(&t); spi->OnRtnTrade(&t); spi->OnRtnOrder(&mine);
            filled=true; mine.VolumeTraded=3; mine.VolumeTotal=7;mine.OrderStatus='1';
        }
        spi->OnRspQryInvestorPosition(nullptr,nullptr,nRequestID,true); return 0;""",
    "ReqQryTradingAccount": """
        CThostFtdcTradingAccountField a{}; strcpy(a.CurrencyID,"CNY"); a.Balance=101; a.Available=81;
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
        if (strcmp(q->BrokerID,"9999")||strcmp(q->InvestorID,"offline")||!q->OrderRef[0]
            ||strcmp(q->InstrumentID,"m2705")||q->VolumeTotalOriginal!=10||q->LimitPrice!=100
            ||q->CombOffsetFlag[0]!='0'||q->CombHedgeFlag[0]!='1'||q->Direction!='0'
            ||q->OrderPriceType!='2'||q->TimeCondition!='3'||q->VolumeCondition!='1') abort();
        if (placed) {CThostFtdcRspInfoField e{};e.ErrorID=77;spi->OnRspOrderInsert(q,&e,nRequestID,true);return 0;}
        placed=true; mine.FrontID=1;mine.SessionID=2;strcpy(mine.OrderRef,q->OrderRef);
        strcpy(mine.OrderSysID,"SYSNEW");strcpy(mine.ExchangeID,"DCE");strcpy(mine.InstrumentID,"m2705");
        mine.VolumeTotalOriginal=10;mine.VolumeTotal=10;mine.Direction='0';mine.CombOffsetFlag[0]='0';
        mine.OrderPriceType='2';mine.TimeCondition='3';mine.VolumeCondition='1';mine.LimitPrice=100;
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
        spi->OnRspQryTrade(&t,nullptr,nRequestID,true);return 0;"""
}

def build(out):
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
        if body is None:
            if name.startswith("Subscribe"): body = ""
            elif name == "GetTradingDay": body = 'return "20261211";'
            else: body = 'abort();'
        methods.append(decl+" override {"+body+"}")
    source = out/"trader.cpp"
    source.write_text('#include "ThostFtdcTraderApi.h"\n#include <cstdlib>\n#include <cstring>\n'
                      +'class Fixture final:public CThostFtdcTraderApi {public:CThostFtdcTraderSpi* spi=nullptr; bool placed=false,filled=false,cancel_attempted=false; CThostFtdcOrderField mine{};\n'
                      +'\n'.join(methods)+'\n};\n'
                      +'CThostFtdcTraderApi* CThostFtdcTraderApi::CreateFtdcTraderApi(const char*,bool){return new Fixture();}\n')
    library=out/("fixture.dylib" if mac else "fixture.so")
    cmd=[os.getenv("CXX","c++"),"-std=c++17","-I",str(header.parent),str(source),"-o",str(library)]
    cmd += ["-dynamiclib","-arch",platform.machine()] if mac else ["-shared","-fPIC"]
    subprocess.run(cmd,check=True)
    return library

