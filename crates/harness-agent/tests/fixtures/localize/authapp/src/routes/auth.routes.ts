import { Router } from 'express';
import { login, logout, refresh } from '../controllers/auth.controller';
import { requireAuth } from '../middleware/authenticate';

export const authRouter = Router();
authRouter.post('/login', login);
authRouter.post('/refresh', refresh);
authRouter.post('/logout', requireAuth, logout);
