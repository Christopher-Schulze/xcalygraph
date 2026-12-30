const { options } = require('../');
const { Store } = require('../lib/kinds');

options({ store: new Store() });
