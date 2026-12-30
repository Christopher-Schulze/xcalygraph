const { helper } = require('./b');
function done(x) {}
function other(x) {}
function run(cb, opts) {
  cb(1);
  opts.onDone(2);
}
class Shop {
  constructor(handler) { this.handler = handler; }
  go() {
    this.handler(1);
    run(this.after);
    run(this.after.bind(this));
  }
  after() {}
}
run(done, { onDone: helper });
new Shop(done);
function wrapped(cb) {
  cb = once(cb);
  cb();
}
wrapped(other);
function none(cb) { cb(); }
none(() => 1);
const each = (list, fn) => list.map((x) => fn(x));
each([], other);
