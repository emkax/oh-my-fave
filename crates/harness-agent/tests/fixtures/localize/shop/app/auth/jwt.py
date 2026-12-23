import jwt

SECRET = "change-me"


def decode_token(token):
    return jwt.decode(token, SECRET, algorithms=["HS256"])


def encode_token(claims):
    return jwt.encode(claims, SECRET, algorithm="HS256")
