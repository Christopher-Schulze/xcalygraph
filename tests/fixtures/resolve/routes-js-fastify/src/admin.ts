import type { FastifyInstance } from 'fastify'

export default async function admin(fastify: FastifyInstance) {
  fastify.addHook('onRequest', onlyAdmins)
  fastify.route({ method: 'POST', url: '/ban', preHandler: audit, handler: ban })
}

async function onlyAdmins() {}
async function audit() {}
async function ban() {}
