from app.models.order import Order, OrderItem
from app.services.pricing import order_total


def test_total_applies_coupon():
    order = Order(user_id="u", items=[OrderItem("a", 10.0, 2)], coupon="WELCOME10")
    assert order_total(order) == 18.0
