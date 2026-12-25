import { Hono } from 'hono'

export const books = new Hono()
  .get('/:id', show)
  .post('/', create)

export const drafts = new Hono().get('/ghost', ghost)

function show() {}
function create() {}
function ghost() {}
