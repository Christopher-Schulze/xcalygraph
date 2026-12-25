import { Queue } from 'bullmq'

export const mail = new Queue('mail')
export const enqueue = () => mail.add('welcome', { to: 'x' })
