#!/usr/bin/env node
const { Command } = require('commander');
const { cancel } = require('./tasks');

const program = new Command();
program.name('shop').hook('preAction', load);
const task = program.command('task');
task.command('cancel <id>').alias('stop').option('-f, --force').action(cancel);
program.addCommand(report());
const unused = new Command('ghost').action(ghost);
program.parse();

function report() { return new Command('report').action(print); }
function load() {}
function print() {}
function ghost() {}
