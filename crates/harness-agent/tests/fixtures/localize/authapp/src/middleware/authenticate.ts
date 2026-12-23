import { verifyAccessToken } from '../services/token.service';

export function requireAuth(req, res, next) {
  const header = req.headers.authorization || '';
  if (!header.startsWith('Bearer ')) {
    return res.status(401).json({ error: 'missing bearer token' });
  }
  const claims = verifyAccessToken(header.slice(7));
  if (!claims) return res.status(401).json({ error: 'invalid token' });
  req.user = { id: claims.sub, sessionId: claims.sid };
  next();
}
