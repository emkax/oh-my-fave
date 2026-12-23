from fastapi import APIRouter, Depends

from app.auth.deps import current_user
from app.models.order import Order
from app.services.pricing import order_total

router = APIRouter(prefix="/orders")


@router.post("/")
def create_order(payload: dict, user=Depends(current_user)):
    order = Order.from_payload(payload, user_id=user.id)
    order.total = order_total(order)
    return order.save()


@router.get("/{order_id}")
def get_order(order_id: str, user=Depends(current_user)):
    return Order.get(order_id, user_id=user.id)
