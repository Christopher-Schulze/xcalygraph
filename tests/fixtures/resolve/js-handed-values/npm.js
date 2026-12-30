const Config = require('@npmcli/config')
class Npm {
  constructor () {
    this.config = new Config({})
  }
}
module.exports = Npm
class Direct {
  constructor () {
    this.config = new Config({})
  }
  run () {
    this.config.get('x')
  }
}
function plain () {
  const c = new Config({})
  c.get('x')
}
