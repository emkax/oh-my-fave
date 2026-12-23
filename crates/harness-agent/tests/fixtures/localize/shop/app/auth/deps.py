from app.auth.jwt import decode_token
from app.models.user import User


def current_user(authorization: str = ""):
    token = authorization.removeprefix("Bearer ")
    claims = decode_token(token)
    return User(id=claims["sub"], email=claims["email"], password_hash="")
