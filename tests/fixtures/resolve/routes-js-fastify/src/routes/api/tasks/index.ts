import type { FastifyInstance } from 'fastify'

export default async function tasks(fastify: FastifyInstance) {
  fastify.patch('/:id', { schema: {} }, update)
}

async function update() {}
