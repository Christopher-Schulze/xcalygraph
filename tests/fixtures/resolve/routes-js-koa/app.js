const Koa = require('koa');
const Router = require('@koa/router');

const app = new Koa();
const router = new Router({ prefix: '/users' });
router.get('user', '/:id', auth, show);
const api = new Router();
api.use('/api', router.routes());
app.use(log);
app.use(api.routes());
app.listen(80);

const spare = new Router();
spare.get('/ghost', ghost);

async function log(ctx, next) { await next(); }
async function auth(ctx, next) { await next(); }
async function show(ctx) {}
async function ghost(ctx) {}
