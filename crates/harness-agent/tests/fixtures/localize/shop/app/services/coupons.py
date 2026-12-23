COUPONS = {"WELCOME10": 0.10, "VIP20": 0.20}


def discount_for(code):
    if not code:
        return 0.0
    return COUPONS.get(code.upper(), 0.0)
