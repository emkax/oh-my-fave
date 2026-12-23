import { MongoClient } from 'mongodb';
import { config } from '../config';

const client = new MongoClient(config.mongoUrl);
export const db = client.db('app');
