import { findUserByEmail, recordLogin } from '../models/user.model';
import { comparePassword } from '../services/password.service';
import { issueTokens, rotateRefreshToken, revokeRefreshToken } from '../services/token.service';

export async function login(req, res) {
  const { email, password } = req.body;
  const user = await findUserByEmail(email);
  if (!user || !(await comparePassword(password, user.passwordHash))) {
    return res.status(401).json({ error: 'invalid credentials' });
  }
  await recordLogin(user.id);
  return res.json(issueTokens(user));
}

export async function refresh(req, res) {
  const tokens = await rotateRefreshToken(req.body.refreshToken);
  if (!tokens) return res.status(401).json({ error: 'session expired' });
  return res.json(tokens);
}

export async function logout(req, res) {
  await revokeRefreshToken(req.user.sessionId);
  return res.status(204).end();
}
