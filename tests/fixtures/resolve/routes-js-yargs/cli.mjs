#!/usr/bin/env node
import yargs from 'yargs'
import { hideBin } from 'yargs/helpers'
import * as serve from './serve.mjs'

yargs(hideBin(process.argv))
  .command('task', 'tasks', (y) => y.command('cancel <id>', 'cancel it', {}, cancel))
  .command(serve)
  .middleware(load)
  .parse()

function cancel(argv) {}
function load(argv) {}
