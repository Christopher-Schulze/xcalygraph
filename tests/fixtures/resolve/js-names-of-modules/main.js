const clone = require("./lib/clone");
const { Log } = require("./lib/log");
const Suite = require("./lib/suite");

const log = new Log();

function module_name(value) {
  return clone(value);
}

function own_parameter(clone) {
  return clone(1);
}

function own_variable(other) {
  const clone = other.make();
  clone(2);
}

function own_pattern({ clone }) {
  try {
    clone(3);
  } catch (clone) {
    clone(4);
  }
}

class Shelf {
  with(name, build) {
    const suite = new Suite(name);
    suite.add(build);
    return this;
  }
  static init() {
    this.refresh();
    return JSON.stringify(this);
  }
  static refresh() {}
  refresh() {}
  draw(runner) {
    var self = this;
    runner.on("draw", function () {
      self.refresh();
    });
  }
}

function lazy() {
  const later = require("./lib/clone");
  return later(5);
}

function evaluated(text) {
  return clone(eval("(" + text + ")"));
}

function defaults(first = new Log(), second = log, { third = Log.open() } = {}) {
  first.warn();
  return [second, third];
}

function second_default(value = log) {
  value.warn();
}

function either(options) {
  const chosen = options.log || log;
  chosen.warn();
}

function Holder(options) {
  this.log = options.log ?? new Log();
}

Holder.prototype.run = function () {
  this.log.warn();
};

module.exports = { Shelf, Holder, module_name, lazy };
