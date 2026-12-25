const router = require('express').Router();
router.get('/:name', (req, res) => read(req.params.name));
module.exports = router;

function read(name) {}
