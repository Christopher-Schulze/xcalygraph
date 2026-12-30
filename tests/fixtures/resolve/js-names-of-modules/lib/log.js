class Log {
  warn() {}
  static open() {
    return new Log();
  }
}

module.exports = { Log };
