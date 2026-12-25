import { Hono } from 'hono'
import { books } from './books'
import { auth } from './auth'

const app = new Hono().basePath('/v1')
app.use('/admin/*', auth)
app.route('/books', books)
app.get('/admin/stats', stats)
export default app

function stats() {}
