import { Hono } from 'hono'

const app = new Hono()
const api = app.basePath('/api')
app.get('/health', health)
api.get('/items', list).post(create)
app.on('PURGE', '/cache', purge)
export default app

function health() {}
function list() {}
function create() {}
function purge() {}
