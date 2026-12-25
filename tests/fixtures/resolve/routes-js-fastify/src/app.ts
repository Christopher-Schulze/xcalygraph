import path from 'node:path'
import autoload from '@fastify/autoload'
import type { FastifyInstance } from 'fastify'
import admin from './admin'

export default async function app(fastify: FastifyInstance) {
  fastify.register(admin, { prefix: '/admin' })
  fastify.register(autoload, { dir: path.join(import.meta.dirname, 'routes') })
}
