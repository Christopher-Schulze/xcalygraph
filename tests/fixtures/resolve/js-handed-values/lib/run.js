const { Store, Part, Stack } = require('./kinds');

function build(store, { stack, extra }) {
  store.open();
  stack.use(1);
  const part = store.part();
  part.open();
  fill(store);
}

const fill = (store) => store.open();

function options(opts) {
  opts.store.open();
}

class Shop {
  constructor(store, opts) {
    this.store = store;
    this.part = opts.part;
  }
  run() {
    this.store.open();
    build(this.store, { stack: new Stack() });
    this.part.open();
  }
}

function shadowed(store) {
  [1].forEach((store) => store.open());
}

function unknown(store) {
  store.open();
}

function rebound(store) {
  store = other();
  store.open();
}

function same(x) {
  return x;
}

module.exports = { build, options, Shop, shadowed, unknown, rebound, same };
