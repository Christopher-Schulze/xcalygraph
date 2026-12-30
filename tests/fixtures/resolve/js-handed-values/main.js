const { Store, Part } = require('./lib/kinds');
const { options, Shop, shadowed, unknown, rebound, same } = require('./lib/run');

function start(given) {
  const store = new Store();
  new Shop(store, { part: new Part() }).run();
  options({ store });
  shadowed(store);
  unknown(given);
  rebound(store);
}
function one() {
  same(new Store()).open();
}
function two() {
  same(new Part()).open();
}
