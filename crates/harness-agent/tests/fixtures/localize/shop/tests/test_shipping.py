from app.services.shipping import shipping_cost


def test_domestic_shipping():
    assert shipping_cost(1, "ID") == 6.5
