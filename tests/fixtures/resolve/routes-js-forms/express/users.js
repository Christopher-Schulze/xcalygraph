const express = require('express');
const db = require('./db');

class Users {
  constructor() {
    this.router = express.Router();
    this.router.get('/ghost', show);
  }
}

const router = express.Router();
router.get('/users', show(db));
router.post('/users', wrap(create));
module.exports = router;

function show(db) { return (req, res) => {}; }
function wrap(handler) { return handler; }
function create(req, res) {}
