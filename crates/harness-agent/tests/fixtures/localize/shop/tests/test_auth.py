from app.auth.jwt import decode_token, encode_token


def test_round_trip():
    assert decode_token(encode_token({"sub": "u"}))["sub"] == "u"
