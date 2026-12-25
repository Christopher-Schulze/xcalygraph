import { Worker } from 'bullmq'
import cron from 'node-cron'

export const worker = new Worker('mail', send)
cron.schedule('0 3 * * *', cleanup)

async function send() {}
function cleanup() {}
