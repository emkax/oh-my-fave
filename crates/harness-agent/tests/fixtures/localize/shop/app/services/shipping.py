def shipping_cost(weight_kg, country):
    base = 5.0 if country == "ID" else 15.0
    return base + 1.5 * weight_kg
