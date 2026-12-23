from app.services.coupons import discount_for


def subtotal(order):
    return sum(item.price * item.quantity for item in order.items)


def order_total(order):
    amount = subtotal(order)
    rate = discount_for(order.coupon)
    return round(amount, 2)
