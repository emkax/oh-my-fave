const hits = new Map();

export function rateLimit(limit = 100) {
  return (req, res, next) => {
    const n = (hits.get(req.ip) || 0) + 1;
    hits.set(req.ip, n);
    if (n > limit) return res.status(429).end();
    next();
  };
}
