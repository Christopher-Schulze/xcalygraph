exports.Suite = require("./lib/suite");
exports.Log = require("./lib/log").Log;
exports = module.exports = Runner;
exports.Suite = require("./lib/suite");

/** @param {string} name */
function Runner(name) {
  this.suite = new exports.Suite(name);
}

Runner.prototype.start = function (hooks) {
  hooks.forEach((hook) => {
    this.suite.add(hook);
  });
};
