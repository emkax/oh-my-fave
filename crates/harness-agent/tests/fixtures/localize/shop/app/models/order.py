from dataclasses import dataclass, field


@dataclass
class OrderItem:
    sku: str
    price: float
    quantity: int = 1


@dataclass
class Order:
    user_id: str
    items: list = field(default_factory=list)
    coupon: str | None = None
    total: float = 0.0

    @classmethod
    def from_payload(cls, payload, user_id):
        items = [OrderItem(**i) for i in payload.get("items", [])]
        return cls(user_id=user_id, items=items, coupon=payload.get("coupon"))

    def save(self):
        return self

    @classmethod
    def get(cls, order_id, user_id):
        return None
