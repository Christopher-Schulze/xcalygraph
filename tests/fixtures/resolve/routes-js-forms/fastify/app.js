const fastify = require('fastify')()
const PREFIX = '/v1'

fastify.addHook('preSerialization', shape)
fastify.get('/x', { preHandler: auth, handler: show })
fastify.register(orders, { prefix: PREFIX })

async function orders(child) {
  child.get('/orders', show)
}

function auth() {}
function show() {}
function shape() {}
