from fastapi import APIRouter, Depends

from app.auth.deps import current_user

router = APIRouter(prefix="/users")


@router.get("/me")
def me(user=Depends(current_user)):
    return {"id": user.id, "email": user.email}
