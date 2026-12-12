from tqsdk_ctp2.snapshot import snapshot

def test_account_and_shfe_rows():
    funds = dict(currency="CNY",ctp_balance=100,ctp_available=80,pre_balance=90,margin=20,
                 position_profit=1,market_value=0,deposit=10,withdraw=0)
    row = dict(exchange="SHFE", instrument="rb2701", direction="2", quantity=3,today=3,date="1",
               margin=20,open_cost=100,position_cost=120,position_profit=2,short_frozen=0,long_frozen=0)
    data,wanted=snapshot(dict(day="20261211",orders=[],trades=[],funds=[funds],
                               positions=[row,dict(row,date="2",today=0,quantity=4)]))
    assert data["accounts"]["CNY"]["available"]==80
    p=data["positions"]["SHFE.rb2701"]
    assert (p["pos_long_today"],p["pos_long_his"],p["volume_long"])==(3,4,7)
    assert (p["margin"],p["position_profit"],p["open_cost_long"],p["position_cost_long"]) == (40,4,100,120)
    assert wanted=={"SHFE.rb2701"}

