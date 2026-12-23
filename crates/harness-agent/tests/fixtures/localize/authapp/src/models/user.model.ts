import { db } from '../db/connection';

export interface User {
  id: string;
  email: string;
  passwordHash: string;
  lastLoginAt?: Date;
}

export async function findUserByEmail(email: string): Promise<User | null> {
  return db.collection('users').findOne({ email });
}

export async function recordLogin(id: string) {
  await db.collection('users').updateOne({ id }, { $set: { lastLoginAt: new Date() } });
}
