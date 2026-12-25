const { Command } = require('commander');
const { Worker } = require('worker_threads');
const { Queue } = require('bullmq');

const program = new Command('tool');
program.hook('preAction', load).hook('postAction', report);
program.addCommand(new Command('sync').action(wrap(sync)));
program.parse();

const jobs = new Queue('mail');
const worker = new Worker('./worker.js', { workerData: jobs });

function wrap(run) { return run; }
function sync() {}
function load() {}
function report() {}
