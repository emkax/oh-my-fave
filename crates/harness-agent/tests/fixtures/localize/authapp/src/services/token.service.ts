import jwt from 'jsonwebtoken';
import { config } from '../config';
import { findSession, saveSession, deleteSession } from '../models/session.model';

export function issueTokens(user) {
  const sid = crypto.randomUUID();
  saveSession({ id: sid, userId: user.id, expiresAt: Date.now() + config.refreshTtlMs });
  const accessToken = jwt.sign({ sub: user.id, sid }, config.jwtSecret, { expiresIn: config.accessTtl });
  const refreshToken = jwt.sign({ sid, type: 'refresh' }, config.jwtSecret, { expiresIn: config.refreshTtl });
  return { accessToken, refreshToken };
}

export function verifyAccessToken(token) {
  try {
    return jwt.verify(token, config.jwtSecret);
  } catch {
    return null;
  }
}

export async function rotateRefreshToken(refreshToken) {
  let claims;
  try {
    claims = jwt.verify(refreshToken, config.jwtSecret);
  } catch {
    return null;
  }
  const session = await findSession(claims.sid);
  if (!session || session.expiresAt < Date.now()) return null;
  await deleteSession(claims.sid);
  return issueTokens({ id: session.userId });
}

export async function revokeRefreshToken(sid) {
  await deleteSession(sid);
}
