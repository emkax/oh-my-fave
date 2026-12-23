import { db } from '../db/connection';

export async function saveSession(session) {
  await db.collection('sessions').insertOne(session);
}

export async function findSession(id) {
  return db.collection('sessions').findOne({ id });
}

export async function deleteSession(id) {
  await db.collection('sessions').deleteOne({ id });
}
