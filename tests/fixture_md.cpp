// Network-free counterpart of the bundled 6.7.13 CTP MdApi.
#include "ThostFtdcMdApi.h"
#include <cassert>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <mutex>
#include <string>

static std::mutex lock;
struct Slot {
    CThostFtdcMdSpi *sink = nullptr;
    int counts[5]{};
    std::string flow;
};
static Slot slots[5];
// An explicit login date selects manual replay, with no synthetic first tick.
static std::string replay_day;
extern "C" void md_replay_day(const char *day) {
    assert(strlen(day) == 8);
    replay_day = day;
}
extern "C" void md_replay_depth(int i, const char *id, const char *day, const char *action,
                                const char *stamp, int ms, int volume, double turnover,
                                double last, double pre, double oi, double bid, int bv,
                                double ask, int av) {
    std::lock_guard<std::mutex> guard(lock);
    CThostFtdcDepthMarketDataField f{};
    assert(i >= 1 && i <= 3 && slots[i].sink);
    assert(strlen(id) < sizeof(f.InstrumentID) && strlen(day) < sizeof(f.TradingDay));
    assert(strlen(action) < sizeof(f.ActionDay) && strlen(stamp) < sizeof(f.UpdateTime));
    strcpy(f.InstrumentID, id);
    strcpy(f.TradingDay, day);
    strcpy(f.ActionDay, action);
    strcpy(f.UpdateTime, stamp);
    f.UpdateMillisec = ms;
    f.Volume = volume;
    f.Turnover = turnover;
    f.LastPrice = last;
    f.PreSettlementPrice = pre;
    f.OpenInterest = oi;
    f.BidPrice1 = bid;
    f.BidVolume1 = bv;
    f.AskPrice1 = ask;
    f.AskVolume1 = av;
    slots[i].sink->OnRtnDepthMarketData(&f);
}
static std::string &flow = slots[0].flow;
extern "C" const char *md_flow_path() { return flow.c_str(); }
static auto &sink = slots[0].sink;
static auto &counts = slots[0].counts;  // login, subscribed IDs, unsubscribed IDs, releases, subscribe calls

static void send(Slot &slot, const char *id, const char *stamp, int ms, double price,
                 const char *day, const char *action="20261211", int volume=123,
                 double amount=321.5, double ask=103) {
    CThostFtdcDepthMarketDataField f{};
    strcpy(f.InstrumentID, id);
    strcpy(f.TradingDay, day);
    strcpy(f.ActionDay, action);
    strcpy(f.UpdateTime, stamp);
    f.UpdateMillisec = ms;
    f.LastPrice = price;
    f.Volume = volume;
    f.Turnover = amount;
    f.OpenInterest = 412;
    f.PreSettlementPrice = 95;
    f.AskPrice1 = ask;
    f.BidPrice1 = 101;
    f.AskVolume1 = 3;
    f.BidVolume1 = 4;
    f.AskPrice2 = std::numeric_limits<double>::max();
    f.BidPrice5 = 97;
    f.BidVolume5 = 10;
    if (slot.sink) slot.sink->OnRtnDepthMarketData(&f);
}

extern "C" int md_count(int i) {
    std::lock_guard<std::mutex> guard(lock);
    return counts[i];
}
extern "C" void md_tick(const char *id, const char *stamp, int ms, double px, const char *day) {
    std::lock_guard<std::mutex> guard(lock);
    send(slots[0], id, stamp, ms, px, day);
}
extern "C" void md_disconnect() {
    std::lock_guard<std::mutex> guard(lock);
    if (sink) sink->OnFrontDisconnected(0x1001);
}

extern "C" void source_tick(int i, const char *id, const char *stamp, int ms, double px,
                            const char *day, const char *action, int volume, double amount, double ask) {
    std::lock_guard<std::mutex> guard(lock);
    send(slots[i], id, stamp, ms, px, day, action, volume, amount, ask);
}
extern "C" int source_count(int i, int field) {
    std::lock_guard<std::mutex> guard(lock);
    return slots[i].counts[field];
}
extern "C" void source_disconnect(int i) {
    std::lock_guard<std::mutex> guard(lock);
    if (slots[i].sink) slots[i].sink->OnFrontDisconnected(0x1001);
}
// Source 3 withholds this contract's ACK until the test has queued its depth frames.
extern "C" void acknowledge_if2703() {
    std::lock_guard<std::mutex> guard(lock);
    CThostFtdcSpecificInstrumentField item{};
    strcpy(item.InstrumentID, "IF2703");
    slots[3].sink->OnRspSubMarketData(&item, nullptr, 0, true);
}
class Fixture final : public CThostFtdcMdApi {
    Slot *slot = &slots[0];
    CThostFtdcMdSpi *spi = nullptr;
    int fronts = 0;
    std::string path;
    bool deny = false;
public:
    explicit Fixture(const char *p): path(p) {}
    void RegisterSpi(CThostFtdcMdSpi *p) override {
        std::lock_guard<std::mutex> guard(lock);
        spi = p;
        if (!p) slot->sink = nullptr;
    }
    void RegisterFront(char *p) override {
        if (!strncmp(p, "tcp://source", 12)) {
            int index = atoi(p+12);
            assert(index>=1 && index<=4);
            slot = &slots[index];
            fronts = 2;
            deny = index == 4;
            return;
        }
        if (!strcmp(p, "tcp://deny:1")) {deny = true; fronts = 2; return;}
        assert(!strcmp(p, fronts++ == 0 ? "tcp://md:1" : "tcp://backup:2"));
    }
    void Init() override {
        std::lock_guard<std::mutex> guard(lock);
        assert(fronts == 2);
        assert(!slot->sink);
        slot->sink = spi;
        slot->flow = path;
        spi->OnFrontConnected();
    }
    void Release() override {
        std::lock_guard<std::mutex> guard(lock);
        assert(!slot->sink);
        ++slot->counts[3];
        delete this;
    }
    int ReqUserLogin(CThostFtdcReqUserLoginField *p, int n) override {
        std::lock_guard<std::mutex> guard(lock);
        assert(!strcmp(p->BrokerID, "9999"));
        if (slot != &slots[0] && !strcmp(p->UserID, "72617031")) {
            assert(!p->Password[0]);
        } else {
            assert(!strcmp(p->UserID, "offline") && !strcmp(p->Password, "example"));
        }
        assert(!strcmp(p->UserProductInfo, "0123456789") ||
               (slot != &slots[0] && !p->UserProductInfo[0]));
        ++slot->counts[0];
        CThostFtdcRspUserLoginField login{};
        strcpy(login.TradingDay,GetTradingDay());
        CThostFtdcRspInfoField err{};
        err.ErrorID = deny ? 3 : 0;
        spi->OnRspUserLogin(&login,&err,0,true);
        return 0;
    }
    int SubscribeMarketData(char **ids, int n) override {
        std::lock_guard<std::mutex> guard(lock);
        ++slot->counts[4];
        slot->counts[1] += n;
        for (int i = 0; i < n; ++i) {
            const char *id = ids[i];
            assert(!strchr(id, '.'));
            if (slot == &slots[3] && !strcmp(id, "IF2703")) continue;
            CThostFtdcSpecificInstrumentField item{};
            strcpy(item.InstrumentID,id);
            CThostFtdcRspInfoField err{};
            if (!strcmp(id,"SP m2701&m2705")) err.ErrorID = 42;
            // A frame may race the acknowledgement.
            if (replay_day.empty() && !strcmp(id, "m2705")) send(*slot, id,"10:00:02",100,102,"20261211");
            // Model a segmented response. The next segment can have no
            // trailing marker, and the request ID stays zero throughout.
            spi->OnRspSubMarketData(&item,&err,0,slot == &slots[3] ? i == 0 : i+1 == n);
            if (!replay_day.empty()) continue;
            if (!strcmp(id, "eg2705")) {
                send(*slot, id,"22:59:59",880,102,slot == &slots[2] ? "" : "20261211");
                continue;
            }
            if (!strcmp(id, "IF2703") || !strcmp(id, "m2705") || err.ErrorID) continue;
            double price = !strncmp(id, "SP ",3) ? std::numeric_limits<double>::max() : 104;
            send(*slot, id,"10:00:02",101,price,"20261211");
        }
        return 0;
    }
    int UnSubscribeMarketData(char **ids, int n) override {
        std::lock_guard<std::mutex> guard(lock);
        slot->counts[2] += n;
        for (int i=0;i<n;++i) {
            CThostFtdcSpecificInstrumentField item{};
            strcpy(item.InstrumentID, ids[i]);
            // A segment can end with a duplicate of the previous response.
            if (slot == &slots[3] && n > 1 && i == 0)
                spi->OnRspUnSubMarketData(&item,nullptr,0,false);
            spi->OnRspUnSubMarketData(&item,nullptr,0,slot == &slots[3] ? i == 0 : i+1 == n);
            send(*slot, ids[i],"14:00:00",0,999,"20261211");
        }
        return 0;
    }
    int Join() override {return 0;}
    const char *GetTradingDay() override {return replay_day.empty() ? "20261211" : replay_day.c_str();}
    void RegisterNameServer(char *) override {abort();}
    void RegisterFensUserInfo(CThostFtdcFensUserInfoField *) override {abort();}
    int SubscribeForQuoteRsp(char **, int) override {abort();}
    int UnSubscribeForQuoteRsp(char **, int) override {abort();}
    int ReqUserLogout(CThostFtdcUserLogoutField *, int) override {abort();}
    int ReqQryMulticastInstrument(CThostFtdcQryMulticastInstrumentField *, int) override {abort();}
};
CThostFtdcMdApi *CThostFtdcMdApi::CreateFtdcMdApi(const char *path, bool udp, bool multicast, bool production) {
    assert(path && *path && !udp && !multicast && production);
    return new Fixture(path);
}
